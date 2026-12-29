//! 文件会话：`Session` 的落盘实现。
//!
//! 一个目录就是一组会话，文件名即会话 id：`<id>.jsonl` 存事件流，
//! `<id>.usage.jsonl` 存用量旁路，`<id>.title` 存界面标题。记录形状见 `AGENTS.md` 会话段与本文件契约测试。
//!
//! 两个目录不是同一个，不要混用：
//!
//! - `root`：会话档案放在哪，由 [`FileSessionStore`] 持有，默认 `<cwd>/.agents/sessions`；
//! - `workspace`：agent 干活的地方，写进 `open` 记录，[`Session::workspace`] 返回它。
//!
//! 两者默认都从当前工作目录派生，但必须分开传：宿主可以让工具在 A 目录跑、档案存到 B 目录。
//!
//! 契约：文件内容 === 已提交轮次，一个不多一个不少；重建只搬磁盘上的事实，不补算。
//!
//! 单写者约束：同一个 `<id>` 同一时刻只被一个**进程**打开写入。`open_at` 通过在
//! `<id>.lock` 上取 `flock(LOCK_EX|LOCK_NB)` 拿到写者席位，拿不到就报错，而不是让两个
//! 写者互相覆盖（一个 `append`、另一个 `rewind` 重写整个文件）。只要只想读（界面预览、
//! 分叉取样、审计脚本），走 [`FileSession::open_snapshot`]：不加锁、不改盘，写操作直接拒绝。

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::error::Error;
use crate::hook::LoopHook;
use crate::message::{Message, Part, Usage};
use crate::runtime::RunId;
use crate::session::{
    ContextPolicy, Identity, Origin, Prefix, RefMode, RefNode, RefStatus, Rewind, Session,
    SessionId, SessionState, Turn, TurnStart, UsageLedger, WindowState,
};

// ───────────────────────────── 目录 ─────────────────────────────

/// 一个目录下的会话集合：文件名就是会话 id。
#[derive(Clone, Debug)]
pub struct FileSessionStore {
    root: PathBuf,
}

/// 列表页的一条：会话 id 与标题。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionEntry {
    /// 会话 id。
    pub id: SessionId,
    /// 用户起的名字；没起过为 `None`。
    pub title: Option<String>,
}

impl Default for FileSessionStore {
    fn default() -> Self {
        Self::at(Self::default_root())
    }
}

impl FileSessionStore {
    /// 默认档案目录：`<cwd>/.agents/sessions`。取不到当前目录时退回相对路径。
    pub fn default_root() -> PathBuf {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(".agents")
            .join("sessions")
    }

    /// 指定档案目录。
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// 当前档案目录。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 开一个新会话并落 `open` 首行。
    ///
    /// `workspace` 是 agent 的干活目录，与档案目录无关；`None` 表示这条会话不绑定工作区。
    pub fn create(
        &self,
        sponsor: Identity,
        responder: Identity,
        workspace: Option<PathBuf>,
        origin: Option<Origin>,
    ) -> Result<FileSession, Error> {
        self.ensure_root()?;
        let id = SessionId::new();
        let path = self.session_path(&id);
        let x = match &origin {
            Some(o) => json!({"parent": o.parent.as_str(), "from": o.from}),
            None => json!({}),
        };
        let open = json!({
            "t": "open", "v": 1, "at": now_ms(),
            "workspace": workspace,
            "sponsor": sponsor,
            "responder": responder,
            "x": x,
        });
        write_new(&path, &[open.to_string()], true)?;
        FileSession::open_at(path)
    }

    /// 打开一个已有会话。
    pub fn open(&self, id: &str) -> Result<FileSession, Error> {
        FileSession::open_at(self.session_path(&SessionId::from_string(id)))
    }

    /// 目录里的每个 `.jsonl` 就是一个会话；`*.usage.jsonl` 是旁路，不是会话。
    pub fn list(&self) -> Result<Vec<SessionId>, Error> {
        let mut out = Vec::new();
        if !self.root.exists() {
            return Ok(out);
        }
        let entries = fs::read_dir(&self.root).map_err(|e| read_err(&self.root, &e))?;
        for entry in entries {
            let path = entry.map_err(|e| read_err(&self.root, &e))?.path();
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if name.ends_with(".usage.jsonl") {
                continue;
            }
            let Some(stem) = name.strip_suffix(".jsonl") else {
                continue;
            };
            if stem.is_empty() {
                continue;
            }
            out.push(SessionId::from_string(stem));
        }
        out.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        Ok(out)
    }

    /// 最近一条：id 以毫秒时间戳开头，按 id 排序即毫秒级创建顺序。
    pub fn latest(&self) -> Result<Option<SessionId>, Error> {
        Ok(self.list()?.pop())
    }

    /// 列表页要的东西：每条会话的 id 与标题。
    ///
    /// 只读 `<id>.title` 旁路小文件，不读会话正文——成本与会话长度无关。
    pub fn catalog(&self) -> Result<Vec<SessionEntry>, Error> {
        let ids = self.list()?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let title = read_title(&self.session_path(&id));
            out.push(SessionEntry { id, title });
        }
        Ok(out)
    }

    /// 子会话列表：扫各文件首行的 `x.parent`，父侧不存子列表。
    pub fn children(&self, parent: &SessionId) -> Result<Vec<SessionId>, Error> {
        let mut out = Vec::new();
        for id in self.list()? {
            if id.as_str() == parent.as_str() {
                continue;
            }
            if let Some(x) = read_open_ext(&self.session_path(&id))?
                && x.get("parent").and_then(Value::as_str) == Some(parent.as_str())
            {
                out.push(id);
            }
        }
        Ok(out)
    }

    /// 只列从某一轮派生的子会话：`from` 等于该轮末尾 `seq` 的那些。
    ///
    /// 同样只读首行：取一个 `from` 不需要把整个会话读回内存。
    pub fn children_at(&self, parent: &SessionId, from: u64) -> Result<Vec<SessionId>, Error> {
        let mut out = Vec::new();
        for id in self.children(parent)? {
            let from_of = read_open_ext(&self.session_path(&id))?
                .and_then(|x| x.get("from").and_then(Value::as_u64));
            if from_of == Some(from) {
                out.push(id);
            }
        }
        Ok(out)
    }

    /// 从第 `turn` 轮起分叉：子会话拿父线的前缀，父线追加一条 `fork` 记录。
    pub fn fork(
        &self,
        from: &FileSession,
        turn: usize,
        sponsor: Identity,
        responder: Identity,
    ) -> Result<FileSession, Error> {
        self.ensure_root()?;
        let prefix = from.prefix_upto(turn)?;
        let id = SessionId::new();
        let path = self.session_path(&id);
        let mut lines = vec![
            json!({
                "t": "open", "v": 1, "at": now_ms(),
                "workspace": from.workspace(),
                "sponsor": sponsor,
                "responder": responder,
                "x": {"parent": from.id().as_str(), "from": prefix.end_seq},
            })
            .to_string(),
        ];
        for (seq, msg) in prefix.messages.iter().enumerate() {
            lines.push(json!({"t": "msg", "seq": seq as u64, "m": strip(msg)}).to_string());
        }
        // 新文件继承父线的落盘策略：关掉 fsync 的宿主不该在分叉处被偷偷 fsync 一次。
        write_new(&path, &lines, from.fsync)?;

        let mut usage = String::new();
        for t in &prefix.turns {
            usage.push_str(&turn_line(t));
            usage.push('\n');
        }
        let usage_file = self.usage_path(&id);
        let usage_lines: Vec<String> = usage.lines().map(str::to_string).collect();
        write_new(&usage_file, &usage_lines, from.fsync)?;

        from.append_fork_record(&id, prefix.end_seq)?;
        FileSession::open_at(path)
    }

    fn session_path(&self, id: &SessionId) -> PathBuf {
        self.root.join(format!("{}.jsonl", id.as_str()))
    }

    fn usage_path(&self, id: &SessionId) -> PathBuf {
        self.root.join(format!("{}.usage.jsonl", id.as_str()))
    }

    fn ensure_root(&self) -> Result<(), Error> {
        fs::create_dir_all(&self.root)
            .map_err(|e| Error::State(format!("创建会话目录失败: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.root, fs::Permissions::from_mode(0o700));
        }
        self.write_gitignore();
        Ok(())
    }

    /// 默认档案目录在 `.agents/sessions` 里时，把 `sessions/` 记进 `.agents/.gitignore`。
    ///
    /// 会话文件是完整对话，落在工作树里必须默认被忽略；只碰 `.agents` 下这一行，不改项目根文件。
    fn write_gitignore(&self) {
        let Some(parent) = self.root.parent() else {
            return;
        };
        let is_agents = parent.file_name().and_then(|s| s.to_str()) == Some(".agents");
        let is_sessions = self.root.file_name().and_then(|s| s.to_str()) == Some("sessions");
        if !(is_agents && is_sessions) {
            return;
        }
        let path = parent.join(".gitignore");
        let recorded = fs::read_to_string(&path)
            .map(|c| c.lines().any(|l| l.trim() == "sessions/"))
            .unwrap_or(false);
        if recorded {
            return;
        }
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
            let _ = file.write_all(b"sessions/\n");
        }
    }
}

// ───────────────────────────── 会话 ─────────────────────────────

/// 本进程已握着的写者席位：`<id>` → (锁文件句柄, 持有几个视图)。
///
/// `flock` 认的是 **open file description**，不是进程：同一个进程里两次独立 `open`
/// 同一把锁文件，第二次照样会 `EWOULDBLOCK`。所以进程内必须自己记一笔——同一进程里的
/// 多个视图（写者 + 只读快照 + 界面预览）是调用方自己安排顺序的事，不该被自己的锁拦住；
/// 真正会互相覆盖的是**跨进程**的两个写者，那才是这把锁要拦的。
#[cfg(unix)]
static SEATS: std::sync::Mutex<Option<std::collections::HashMap<PathBuf, (std::fs::File, usize)>>> =
    std::sync::Mutex::new(None);

/// 抢（或续持）写者席位。别的进程占着就报错，不排队、不等。
#[cfg(unix)]
fn acquire_seat(path: &Path) -> Result<(), Error> {
    use std::os::unix::io::AsRawFd;

    let mut guard = SEATS.lock().unwrap_or_else(|e| e.into_inner());
    let seats = guard.get_or_insert_with(Default::default);
    if let Some((_, holders)) = seats.get_mut(path) {
        *holders += 1;
        return Ok(());
    }

    let lock_path = path.with_extension("lock");
    if let Some(dir) = lock_path.parent()
        && !dir.as_os_str().is_empty()
    {
        fs::create_dir_all(dir).map_err(|e| Error::State(format!("创建会话目录失败: {e}")))?;
    }
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| read_err(&lock_path, &e))?;
    // SAFETY: fd 属于刚打开、随后存进 `SEATS` 的 `File`；`flock` 只碰这个 fd。
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(code) if code == libc::EWOULDBLOCK => Err(Error::State(format!(
                "会话已被另一个进程打开（单写者）: {}；只想读请用 FileSession::open_snapshot",
                path.display()
            ))),
            _ => Err(Error::State(format!(
                "锁会话失败 {}: {err}",
                lock_path.display()
            ))),
        };
    }
    seats.insert(path.to_path_buf(), (file, 1));
    Ok(())
}

/// 还席位：最后一个持有者离开时关 fd，`flock` 随 close 释放。
#[cfg(unix)]
fn release_seat(path: &Path) {
    let mut guard = SEATS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(seats) = guard.as_mut() else { return };
    let Some((_, holders)) = seats.get_mut(path) else {
        return;
    };
    *holders -= 1;
    if *holders == 0 {
        // 移除即 drop → close → 解锁。
        seats.remove(path);
    }
}

#[cfg(unix)]
impl Drop for FileSession {
    fn drop(&mut self) {
        if self.seated {
            release_seat(&self.path);
        }
    }
}

/// 文件会话：`append` 追一行，`load` 读回全部，状态下挂在 `SessionState`。
pub struct FileSession {
    id: SessionId,
    path: PathBuf,
    workspace: Option<PathBuf>,
    sponsor: Identity,
    responder: Identity,
    messages: Vec<Message>,
    state: SessionState,
    fsync: bool,
    /// 只读视图（`open_snapshot`）：任何写操作都拒绝。
    readonly: bool,
    /// 是否握着写者席位（`open_at` 拿的，跨进程互斥）。
    #[cfg(unix)]
    seated: bool,
}

impl FileSession {
    /// 从一个具体文件打开，成为本进程的**写者**（不存在的文件按空会话处理，首次 `append` 时创建）。
    ///
    /// 别的进程已经握着这个会话就报 `Error::State`——宁可报错，也不让两个写者互相覆盖。
    pub fn open_at(path: PathBuf) -> Result<Self, Error> {
        #[cfg(unix)]
        acquire_seat(&path)?;
        let mut me = Self::load(path, false)?;
        #[cfg(unix)]
        {
            me.seated = true;
        }
        Ok(me)
    }

    /// 以**只读视图**打开同一个会话：不加锁、不改盘（末行残片只忽略不截断），写操作一律报错。
    ///
    /// 给「写者正在跑、我只想看一眼」的场合用：读盘是安全的，写盘不是。
    pub fn open_snapshot(path: PathBuf) -> Result<Self, Error> {
        Self::load(path, true)
    }

    fn load(path: PathBuf, readonly: bool) -> Result<Self, Error> {
        if path.to_string_lossy().ends_with(".usage.jsonl") {
            return Err(Error::State(format!(
                "那是用量旁路，不是会话: {}",
                path.display()
            )));
        }
        let id = SessionId::from_string(
            path.file_stem()
                .and_then(|s| s.to_str())
                .ok_or_else(|| Error::State(format!("会话文件名即 id: {}", path.display())))?,
        );
        let mut sponsor = Identity::Human("user".into());
        let mut responder = Identity::Agent("agent".into());
        let mut workspace = None;
        let mut messages = Vec::new();
        let mut base = 0;
        let mut brief = None;
        let mut refs: Vec<Arc<RefNode>> = Vec::new();
        let mut origin = None;

        if path.exists() {
            let (records, truncate_to) = read_records(&path)?;
            if let Some(at) = truncate_to {
                // 末行是崩溃残行：物理截掉，否则后续 append 全接在坏行后面。
                // 只读视图不动别人的盘：残行直接忽略，写者下次进来自己收拾。
                if !readonly {
                    let file = OpenOptions::new()
                        .write(true)
                        .open(&path)
                        .map_err(|e| read_err(&path, &e))?;
                    file.set_len(at).map_err(|e| read_err(&path, &e))?;
                }
            }
            for rec in records {
                match rec.get("t").and_then(Value::as_str) {
                    Some("open") => {
                        if let Some(v) = rec.get("sponsor") {
                            sponsor = from_value(v)?;
                        }
                        if let Some(v) = rec.get("responder") {
                            responder = from_value(v)?;
                        }
                        workspace = rec
                            .get("workspace")
                            .and_then(Value::as_str)
                            .map(PathBuf::from);
                        if let Some(parent) = rec["x"].get("parent").and_then(Value::as_str) {
                            origin = Some(Origin {
                                parent: SessionId::from_string(parent),
                                from: rec["x"].get("from").and_then(Value::as_u64).unwrap_or(0),
                            });
                        }
                    }
                    Some("msg") => messages.push(from_value(&rec["m"])?),
                    Some("base") => {
                        base = rec.get("seq").and_then(Value::as_u64).unwrap_or(0);
                        brief = rec
                            .get("brief")
                            .and_then(Value::as_str)
                            .map(Arc::<str>::from);
                    }
                    Some("ref") => {
                        if let Some(node) = read_ref(&rec) {
                            refs.push(Arc::new(node));
                        }
                    }
                    _ => {} // fork 及不认识的记录一律忽略
                }
            }
        }

        let (turns, spent) = read_usage(&usage_path(&path))?;
        let mut state = SessionState::default();
        state.restore(
            messages.len() as u64,
            turns,
            WindowState { base, brief, refs },
            UsageLedger {
                last_prompt_tokens: None,
                spent,
            },
        );
        if let Some(origin) = origin {
            state.set_origin(origin);
        }
        state.set_title(read_title(&path));
        Ok(Self {
            id,
            path,
            workspace,
            sponsor,
            responder,
            messages,
            state,
            fsync: true,
            readonly,
            #[cfg(unix)]
            seated: false,
        })
    }

    /// 是不是只读视图（`open_snapshot` 打的）。
    pub fn is_readonly(&self) -> bool {
        self.readonly
    }

    /// 只读视图上任何写操作都在这里被挡住——不在深处留下一半写入。
    fn ensure_writable(&self) -> Result<(), Error> {
        if self.readonly {
            return Err(Error::State(format!(
                "只读视图不能写会话: {}",
                self.path.display()
            )));
        }
        Ok(())
    }

    /// 关掉逐行 `sync_data`（批量导入、离线重放时换吞吐）。默认开：拔电不丢已提交的消息。
    #[must_use]
    pub fn with_fsync(mut self, on: bool) -> Self {
        self.fsync = on;
        self
    }

    /// 装一个轮内钩子。
    #[must_use]
    pub fn hook(mut self, hook: impl LoopHook + 'static) -> Self {
        self.state.push_hook(Arc::new(hook));
        self
    }

    /// 装一个上下文策略。
    #[must_use]
    pub fn context_policy(mut self, policy: impl ContextPolicy + 'static) -> Self {
        self.state.set_policy(Box::new(policy));
        self
    }

    /// 声明上下文上限。
    #[must_use]
    pub fn context_limit(mut self, limit: u32) -> Self {
        self.state.set_context_limit(limit);
        self
    }

    /// 声明占用比阈值。
    #[must_use]
    pub fn pressure_at(mut self, ratio: f32) -> Self {
        self.state.set_pressure_at(ratio);
        self
    }

    /// 会话文件路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 文件还不存在时补一条 `open` 首行：首行即会话本身，缺了它 `sponsor` / `responder`
    /// 就成了读侧的默认值——那是在虚构身份。
    fn ensure_open(&self) -> Result<(), Error> {
        self.ensure_writable()?;
        if self.path.exists() {
            return Ok(());
        }
        if let Some(dir) = self.path.parent()
            && !dir.as_os_str().is_empty()
        {
            fs::create_dir_all(dir).map_err(|e| Error::State(format!("创建会话目录失败: {e}")))?;
        }
        let open = json!({
            "t": "open", "v": 1, "at": now_ms(),
            "workspace": self.workspace,
            "sponsor": self.sponsor,
            "responder": self.responder,
            "x": match &self.state.origin() {
                Some(o) => json!({"parent": o.parent.as_str(), "from": o.from}),
                None => json!({}),
            },
        });
        write_new(&self.path, &[open.to_string()], self.fsync)
    }

    /// 落档前的整形：清 `reasoning`、把内联图片溢出到 `images/` 并改写成路径引用。
    fn argv_strip(&self, msg: &Message) -> Result<Message, Error> {
        let mut stored = msg.clone();
        stored.reasoning = None;
        if !stored
            .content
            .iter()
            .any(|p| matches!(p, Part::Image { .. }))
        {
            return Ok(stored);
        }
        let dir = self.image_dir();
        fs::create_dir_all(&dir)
            .map_err(|e| Error::State(format!("创建图片目录失败 {}: {e}", dir.display())))?;
        for part in &mut stored.content {
            let Part::Image { mime, data, detail } = part else {
                continue;
            };
            // 解不出来就原样留在档案里：宁肯文件大一点，也不能写出一份坏图。
            let Some(bytes) = crate::base64::base64_decode(data) else {
                continue;
            };
            let path = dir.join(format!("{}{}", image_name(&bytes), image_ext(mime)));
            if !path.exists() {
                fs::write(&path, &bytes)
                    .map_err(|e| Error::State(format!("写出图片失败 {}: {e}", path.display())))?;
            }
            *part = Part::ImageFile {
                mime: mime.clone(),
                detail: detail.clone(),
                path: path.display().to_string().into(),
            };
        }
        Ok(stored)
    }

    /// 图片库目录：与档案同级的 `images/`，同一 root 下的会话共享（内容寻址，天然去重）。
    fn image_dir(&self) -> PathBuf {
        self.path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("images")
    }

    /// 把当前视图游标落成一条 `base` 记录：宿主滑动窗口后调一次，重启才看得见。
    pub fn persist_window(&mut self) -> Result<(), Error> {
        let window = self.state.window();
        if window.base == 0 && window.brief.is_none() {
            return Ok(());
        }
        let line = json!({
            "t": "base", "v": 1, "at": now_ms(), "seq": window.base,
            "brief": window.brief.as_deref(),
        });
        append_line(&self.path, &line.to_string(), self.fsync)
    }

    /// 追加一条 `ref` 记录并同步到内存视图（§4.4）：把一段 `seq` 区间在请求视图里
    /// 换成摘要或占位。宿主编排 join 后回灌子会话内容、或压掉一段旧区间时用。
    pub fn append_ref(&mut self, node: RefNode) -> Result<(), Error> {
        let line = json!({
            "t": "ref", "v": 1, "at": now_ms(),
            "span": [node.span.0, node.span.1],
            "into": node.into.as_str(),
            "mode": match node.mode {
                RefMode::Summary => "summary",
                RefMode::Reference => "reference",
                RefMode::Inline => "inline",
            },
            "summary": node.summary.as_deref(),
            "status": match node.status {
                RefStatus::Ok => "ok",
                RefStatus::Pending => "pending",
                RefStatus::Failed => "failed",
            },
        });
        self.ensure_open()?;
        append_line(&self.path, &line.to_string(), self.fsync)?;
        self.state.push_ref(node);
        Ok(())
    }

    /// 父线留一条 `fork` 记录，指向派生的子会话。
    pub fn append_fork_record(&self, into: &SessionId, from_seq: u64) -> Result<(), Error> {
        self.ensure_writable()?;
        let line =
            json!({"t": "fork", "v": 1, "at": now_ms(), "from": from_seq, "into": into.as_str()});
        append_line(&self.path, &line.to_string(), self.fsync)
    }

    /// 物理截断：文件里只留前 `keep` 条消息，用量台账跟着裁。
    ///
    /// `fork` / `ref` 这类派生记录按边界过滤：指向已删区间的丢弃，仍有效的原样保留
    /// （子会话可能还引用那段前缀）；不认识的宿主记录一律保留——库不替宿主做删除决定。
    pub fn truncate_files(&self, keep: u64, keep_turns: usize) -> Result<(), Error> {
        self.ensure_writable()?;
        let open = read_open_record(&self.path)?;
        let mut out = String::new();
        if let Some(open) = open {
            out.push_str(&open);
            out.push('\n');
        }
        for (seq, msg) in self.messages.iter().take(keep as usize).enumerate() {
            let line = json!({"t": "msg", "seq": seq as u64, "m": strip(msg)});
            out.push_str(&line.to_string());
            out.push('\n');
        }
        for line in derived_lines(&self.path, keep)? {
            out.push_str(&line);
            out.push('\n');
        }
        let window = self.state.window();
        if window.base > 0 && window.base <= keep {
            let line = json!({
                "t": "base", "v": 1, "at": now_ms(), "seq": window.base,
                "brief": window.brief.as_deref(),
            });
            out.push_str(&line.to_string());
            out.push('\n');
        }
        write_atomic(&self.path, &out, self.fsync)?;

        let mut usage = String::new();
        for t in self.state.turns().iter().take(keep_turns) {
            usage.push_str(&turn_line(t));
            usage.push('\n');
        }
        write_atomic(&usage_path(&self.path), &usage, self.fsync)
    }
}

impl Session for FileSession {
    fn id(&self) -> &SessionId {
        &self.id
    }

    fn sponsor(&self) -> &Identity {
        &self.sponsor
    }

    fn responder(&self) -> &Identity {
        &self.responder
    }

    fn workspace(&self) -> Option<&Path> {
        self.workspace.as_deref()
    }

    fn state(&self) -> &SessionState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut SessionState {
        &mut self.state
    }

    /// 标题落进旁路小文件（`<id>.title`）：列表页只读它，不必把会话读回内存。
    ///
    /// 清除即写入空文件，读回为 `None`；会话正文一行不动。
    fn set_title(&mut self, title: Option<String>) -> Result<(), Error> {
        self.ensure_writable()?;
        let clean = crate::session::normalize_title(title);
        let text = clean.as_deref().unwrap_or_default();
        if let Some(dir) = self.path.parent()
            && !dir.as_os_str().is_empty()
        {
            fs::create_dir_all(dir).map_err(|e| Error::State(format!("创建会话目录失败: {e}")))?;
        }
        write_atomic(&title_path(&self.path), &format!("{text}\n"), self.fsync)?;
        self.state.set_title(clean);
        Ok(())
    }

    fn append(&mut self, msg: &Message) -> Result<(), Error> {
        self.ensure_open()?;
        let seq = self.messages.len() as u64;
        // 图片溢出成文件、档案只留路径：几张大图就能把会话文件顶到几十兆，
        // 而它每轮都要被整份复制。内存与磁盘保持同一份形态，回放才知道图在哪。
        let stored = self.argv_strip(msg)?;
        let line = json!({"t": "msg", "seq": seq, "m": stored});
        append_line(&self.path, &line.to_string(), self.fsync)?;
        self.messages.push(stored);
        Ok(())
    }

    fn load(&mut self) -> Result<Vec<Message>, Error> {
        Ok(self.messages.clone())
    }

    /// 用量旁路：一行一轮，`seq` 对齐到本轮产出的第一条消息。
    fn record_turn(&mut self, turn: &Turn) -> Result<(), Error> {
        self.ensure_open()?;
        append_line(&usage_path(&self.path), &turn_line(turn), self.fsync)
    }

    fn rewind(&mut self, turn: usize) -> Result<Rewind, Error> {
        self.ensure_writable()?;
        let planned = self.state.plan_rewind(turn);
        if planned.dropped_turns == 0 {
            return Ok(planned);
        }
        let keep_turns = planned.effective;
        let keep = self
            .state
            .turns()
            .get(keep_turns)
            .map(|t| t.input.start)
            .unwrap_or(self.messages.len() as u64);
        // 先收状态再落文件：`truncate_files` 要按修正后的游标写 `base` 记录
        self.messages.truncate(keep as usize);
        self.state.truncate_to(keep, keep_turns);
        self.truncate_files(keep, keep_turns)?;
        Ok(planned)
    }

    fn prefix_upto(&self, turn: usize) -> Result<Prefix, Error> {
        if turn > self.state.turns().len() {
            return Err(Error::State(format!("轮次越界: 请求 {turn}")));
        }
        let planned = self.state.plan_rewind(turn);
        let keep_turns = planned.effective;
        let end_seq = self
            .state
            .turns()
            .get(keep_turns)
            .map(|t| t.input.start)
            .unwrap_or(self.messages.len() as u64);
        let turns = self.state.turns()[..keep_turns].to_vec();
        let spent = turns
            .iter()
            .filter_map(|t| t.usage)
            .fold(Usage::default(), |mut a, u| {
                a.prompt_tokens += u.prompt_tokens;
                a.completion_tokens += u.completion_tokens;
                a.total_tokens += u.total_tokens;
                a
            });
        Ok(Prefix {
            messages: self.messages[..end_seq as usize].to_vec(),
            turns,
            spent,
            end_seq,
        })
    }
}

// ───────────────────────────── 文件细节 ─────────────────────────────

fn from_value<T: serde::de::DeserializeOwned>(v: &Value) -> Result<T, Error> {
    serde_json::from_value(v.clone()).map_err(|e| Error::State(format!("会话记录损坏: {e}")))
}

fn now_ms() -> u64 {
    web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn read_err(path: &Path, e: &std::io::Error) -> Error {
    Error::State(format!("读会话失败 {}: {e}", path.display()))
}

/// 逐行解析记录（§6.2）。
///
/// 最后一个非空行坏了是崩溃残行：返回应截断到的字节偏移，由调用方把文件截掉。
/// 中间任何一行坏了直接报错——继续读会产出错误上下文，静默跳过等于伪造历史。
fn read_records(path: &Path) -> Result<(Vec<Value>, Option<u64>), Error> {
    let file = fs::File::open(path).map_err(|e| read_err(path, &e))?;
    let mut reader = BufReader::new(file);
    let mut raw: Vec<(u64, u64, Vec<u8>)> = Vec::new();
    let mut offset = 0u64;
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = reader
            .read_until(b'\n', &mut line)
            .map_err(|e| read_err(path, &e))?;
        if n == 0 {
            break;
        }
        let start = offset;
        offset += n as u64;
        raw.push((start, offset, line.clone()));
    }
    let last = raw.iter().rposition(|(_, _, l)| !l.trim_ascii().is_empty());
    let mut records = Vec::new();
    for (i, (start, _, bytes)) in raw.iter().enumerate() {
        if bytes.trim_ascii().is_empty() {
            continue;
        }
        let parsed = std::str::from_utf8(bytes)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(t.trim()).ok());
        match parsed {
            Some(v) => records.push(v),
            None if Some(i) == last => return Ok((records, Some(*start))),
            None => {
                return Err(Error::Config(format!(
                    "会话文件第 {} 行损坏: {}",
                    i + 1,
                    path.display()
                )));
            }
        }
    }
    Ok((records, None))
}

fn usage_path(session: &Path) -> PathBuf {
    session.with_extension("usage.jsonl")
}

fn title_path(session: &Path) -> PathBuf {
    session.with_extension("title")
}

/// 读标题旁路：文件不存在、读不出、非 UTF-8 或只有空白，一律 `None`。
///
/// 旁路损坏只降级、不能让会话读不回来（§6.2 对旁路的一般规则）。
fn read_title(session: &Path) -> Option<String> {
    let text = fs::read_to_string(title_path(session)).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// 落盘前清掉思考内容：`reasoning` 只是给人看的过程，不进档案。
/// 内容寻址的图片文件名：同图不同会话只存一份。
///
/// 用的是一次 SipHash 的 64 位值，碰撞概率可忽略；即便将来换了哈希函数，
/// 旧档案里记的是完整路径，读仍然成功，只是多存一份。
fn image_name(bytes: &[u8]) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// MIME → 文件扩展名；未知类型存成 `.bin`（读回时 MIME 仍按片段的 `mime` 走）。
fn image_ext(mime: &str) -> &'static str {
    match mime.rsplit('/').next().unwrap_or_default() {
        "png" => ".png",
        "jpeg" | "jpg" => ".jpg",
        "webp" => ".webp",
        "gif" => ".gif",
        "bmp" => ".bmp",
        "svg+xml" => ".svg",
        _ => ".bin",
    }
}

fn strip(msg: &Message) -> Message {
    let mut stored = msg.clone();
    stored.reasoning = None;
    stored
}

fn append_line(path: &Path, line: &str, fsync: bool) -> Result<(), Error> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| Error::State(format!("打开会话文件失败: {e}")))?;
    writeln!(file, "{line}").map_err(|e| Error::State(format!("写入会话失败: {e}")))?;
    file.flush()
        .map_err(|e| Error::State(format!("刷新会话失败: {e}")))?;
    if fsync {
        file.sync_data()
            .map_err(|e| Error::State(format!("同步会话失败: {e}")))?;
    }
    Ok(())
}

/// 从零建一个文件并写入若干行（`create_new`：不覆盖已有档案）。
fn write_new(path: &Path, lines: &[String], fsync: bool) -> Result<(), Error> {
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|e| Error::State(format!("创建会话文件失败: {e}")))?;
    for line in lines {
        writeln!(file, "{line}").map_err(|e| Error::State(format!("写入会话失败: {e}")))?;
    }
    file.flush()
        .map_err(|e| Error::State(format!("刷新会话失败: {e}")))?;
    if fsync {
        file.sync_data()
            .map_err(|e| Error::State(format!("同步会话失败: {e}")))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn write_atomic(path: &Path, body: &str, fsync: bool) -> Result<(), Error> {
    let tmp = path.with_extension("tmp");
    {
        let mut file =
            fs::File::create(&tmp).map_err(|e| Error::State(format!("重写会话失败: {e}")))?;
        file.write_all(body.as_bytes())
            .map_err(|e| Error::State(format!("重写会话失败: {e}")))?;
        file.flush()
            .map_err(|e| Error::State(format!("刷新会话失败: {e}")))?;
        if fsync {
            file.sync_data()
                .map_err(|e| Error::State(format!("同步会话失败: {e}")))?;
        }
    }
    fs::rename(&tmp, path).map_err(|e| Error::State(format!("替换会话失败: {e}")))
}

/// 派生记录（`fork` / `ref` / 宿主扩展）里在截断后仍然有效的那几行，原样返回。
fn derived_lines(path: &Path, keep: u64) -> Result<Vec<String>, Error> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let file = fs::File::open(path).map_err(|e| read_err(path, &e))?;
    let mut out = Vec::new();
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|e| read_err(path, &e))?;
        let Ok(rec) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match rec.get("t").and_then(Value::as_str) {
            Some("open") | Some("msg") | Some("base") => {}
            Some("fork") => {
                if rec.get("from").and_then(Value::as_u64).unwrap_or(0) <= keep {
                    out.push(line);
                }
            }
            Some("ref") => {
                if rec["span"][1].as_u64().unwrap_or(0) <= keep {
                    out.push(line);
                }
            }
            _ => out.push(line),
        }
    }
    Ok(out)
}

/// 解析一条 `ref` 记录（§4.4）。区间为空或缺 `into` 的记录无从替换，丢弃。
fn read_ref(rec: &Value) -> Option<RefNode> {
    let start = rec["span"][0].as_u64()?;
    let end = rec["span"][1].as_u64()?;
    let into = rec.get("into").and_then(Value::as_str)?;
    if end <= start {
        return None;
    }
    Some(RefNode {
        span: (start, end),
        into: SessionId::from_string(into),
        mode: match rec.get("mode").and_then(Value::as_str) {
            Some("reference") => RefMode::Reference,
            Some("inline") => RefMode::Inline,
            _ => RefMode::Summary,
        },
        summary: rec.get("summary").and_then(Value::as_str).map(Arc::from),
        status: match rec.get("status").and_then(Value::as_str) {
            Some("pending") => RefStatus::Pending,
            Some("failed") => RefStatus::Failed,
            _ => RefStatus::Ok,
        },
    })
}

/// 首行即 `open` 事件（§4.1）：只看第一行，不把整个文件读进内存。
fn read_open_record(path: &Path) -> Result<Option<String>, Error> {
    if !path.exists() {
        return Ok(None);
    }
    let file = fs::File::open(path).map_err(|e| read_err(path, &e))?;
    let mut first = String::new();
    BufReader::new(file)
        .read_line(&mut first)
        .map_err(|e| read_err(path, &e))?;
    let line = first.trim_end();
    Ok(serde_json::from_str::<Value>(line)
        .ok()
        .filter(|v| v["t"] == "open")
        .map(|_| line.to_string()))
}

fn read_open_ext(path: &Path) -> Result<Option<Value>, Error> {
    let Some(line) = read_open_record(path)? else {
        return Ok(None);
    };
    let v: Value =
        serde_json::from_str(&line).map_err(|e| Error::State(format!("会话记录损坏: {e}")))?;
    Ok(v.get("x").cloned())
}

/// 一行一轮：`input` 是本轮吃进的 `seq` 区间，`output` 是产出条数。
fn turn_line(t: &Turn) -> String {
    let start = match t.start {
        TurnStart::Prompt => "prompt",
        TurnStart::Injected => "injected",
        TurnStart::ToolLoop => "tool_loop",
    };
    json!({
        "index": t.index,
        "run": t.run.as_str(),
        "iteration": t.iteration,
        "input": [t.input.start, t.input.end],
        "output": t.output,
        "tools": t.tools,
        "start": start,
        "usage": t.usage,
        "dur_ms": t.duration.as_millis() as u64,
    })
    .to_string()
}

fn read_usage(path: &Path) -> Result<(Vec<Turn>, Usage), Error> {
    let mut turns = Vec::new();
    let mut spent = Usage::default();
    if !path.exists() {
        return Ok((turns, spent));
    }
    let file = fs::File::open(path).map_err(|e| read_err(path, &e))?;
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|e| read_err(path, &e))?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(rec) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        // 端点不给 usage 时旁路行里是 `null`：按没有处理，不编数字。
        let usage: Option<Usage> = match rec.get("usage") {
            None | Some(Value::Null) => None,
            Some(u) => Some(from_value(u)?),
        };
        let start = match rec["start"].as_str() {
            Some("injected") => TurnStart::Injected,
            Some("tool_loop") => TurnStart::ToolLoop,
            _ => TurnStart::Prompt,
        };
        let input = (
            rec["input"][0].as_u64().unwrap_or(0),
            rec["input"][1].as_u64().unwrap_or(0),
        );
        turns.push(Turn {
            index: turns.len(),
            run: RunId::from(rec["run"].as_str().unwrap_or("").to_string()),
            iteration: rec["iteration"].as_u64().unwrap_or(0) as usize,
            input: input.0..input.1,
            output: rec["output"].as_u64().unwrap_or(0),
            tools: rec["tools"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            start,
            usage,
            duration: Duration::from_millis(rec["dur_ms"].as_u64().unwrap_or(0)),
        });
        if let Some(u) = usage {
            spent.prompt_tokens += u.prompt_tokens;
            spent.completion_tokens += u.completion_tokens;
            spent.total_tokens += u.total_tokens;
        }
    }
    Ok((turns, spent))
}
