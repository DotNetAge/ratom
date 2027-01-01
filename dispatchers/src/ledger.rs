//! 子会话账本：一条父会话派过哪些子任务、落到哪条子会话、收过没有、通知过没有。
//!
//! 落在**宿主给的目录**里（一个父会话一份 `{parent}.children.json`）。它是编排包唯一的
//! 持久状态：宿主重启后靠它认出「这批子会话还在，结论还没交回来」。

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ChildRecord {
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// `running`（已起跑）/ `queued`（等 run 名额）/ `answer` / `needs_input` / `failed` /
    /// `cancelled` / `timeout` / `not_started`（派活那一步就没成）。
    pub state: String,
    pub created_at: String,
    /// 已经被 `collect_result` 取走过完整结果。取走不是删除：点名还能再收一次。
    #[serde(default)]
    pub harvested: bool,
    /// 这一批「全部落定」已经被看护器通知过（给父会话补过一句、并把父会话起过一轮）。
    /// 每批派活只通知一次，否则父会话跑完再来一轮、看护再见它空闲就会无限重启。
    #[serde(default)]
    pub notified: bool,
}

fn children_path(dir: &Path, parent: &str) -> PathBuf {
    dir.join(format!("{parent}.children.json"))
}

/// 读账本。坏文件当空账本——账本丢了不该让会话跑不起来。
pub fn read(dir: &Path, parent: &str) -> Vec<ChildRecord> {
    let Ok(text) = std::fs::read_to_string(children_path(dir, parent)) else {
        return Vec::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

pub fn write(dir: &Path, parent: &str, rows: &[ChildRecord]) {
    let _ = std::fs::create_dir_all(dir);
    let text = serde_json::to_string_pretty(rows).unwrap_or_else(|_| "[]".to_string());
    let _ = std::fs::write(children_path(dir, parent), text);
}

/// 追加一条记录并落盘：多批派活是往里加，不是覆盖（覆盖会把上一批的子会话弄丢）。
pub fn append(dir: &Path, parent: &str, row: ChildRecord) {
    let mut rows = read(dir, parent);
    rows.push(row);
    write(dir, parent, &rows);
}

/// `created_at` 用的 UTC 秒级时间戳（账本只用它排序与人看）。
pub fn now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (y, mo, d, hh, mm, ss) = civil(secs as i64);
    format!("{y:04}-{mo:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

fn civil(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (hh, mm, ss) = (
        (rem / 3600) as u32,
        ((rem % 3600) / 60) as u32,
        (rem % 60) as u32,
    );
    // Howard Hinnant 的 civil_from_days。
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if mo <= 2 { y + 1 } else { y }, mo, d, hh, mm, ss)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledger_roundtrips_on_disk() {
        let dir = std::env::temp_dir().join(format!("ratom-disp-ledger-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rows = vec![ChildRecord {
            task_id: "t1".into(),
            session: Some("s-abc".into()),
            state: "answer".into(),
            created_at: now_iso(),
            harvested: false,
            notified: false,
        }];
        write(&dir, "s-parent", &rows);
        let back = read(&dir, "s-parent");
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].task_id, "t1");
        assert_eq!(back[0].session.as_deref(), Some("s-abc"));
        assert!(!back[0].harvested);
        // 没账本的会话读成空，不报错。
        assert!(read(&dir, "s-none").is_empty());

        // 追加不丢上一批。
        append(
            &dir,
            "s-parent",
            ChildRecord {
                task_id: "t2".into(),
                session: None,
                state: "not_started".into(),
                created_at: now_iso(),
                harvested: false,
                notified: false,
            },
        );
        let back = read(&dir, "s-parent");
        assert_eq!(back.len(), 2, "第二批是追加，不是覆盖");
        assert_eq!(back[1].task_id, "t2");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn now_iso_is_utc_seconds() {
        let s = now_iso();
        assert_eq!(s.len(), 20, "{s}");
        assert!(s.ends_with('Z'));
    }
}
