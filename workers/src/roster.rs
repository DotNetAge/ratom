//! 本轮在册的子会话句柄。
//!
//! 这是本包唯一保存状态的地方，而且只保存**句柄**，不保存结论、不落盘：
//! 结论每次现问宿主（[`crate::AgentHost::wait`]）。所以父会话重启即失，符合本包
//! 「没有账本、状态活在宿主内存里」的口径。
//!
//! 目的只有一个：模型说「等齐」时不必把一串 id 再抄一遍——在册的就是它这一轮派的。

use std::sync::{Arc, Mutex, MutexGuard};

use crate::handle::AgentHandle;

/// 一次工具装到一条会话上时共用的在册表。
#[derive(Clone, Default)]
pub struct Roster {
    inner: Arc<Mutex<Vec<AgentHandle>>>,
}

impl Roster {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, Vec<AgentHandle>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 记下新起的句柄；重复登记只留一份，顺序按第一次出现。
    pub fn remember(&self, handle: AgentHandle) {
        let mut all = self.lock();
        if !all.contains(&handle) {
            all.push(handle);
        }
    }

    /// 现在在册的句柄（快照，调用方拿去等）。
    pub fn snapshot(&self) -> Vec<AgentHandle> {
        self.lock().clone()
    }

    /// 划掉一条（收掉之后调用）。
    pub fn forget(&self, handle: &AgentHandle) {
        self.lock().retain(|h| h != handle);
    }

    /// 清空在册表。
    pub fn clear(&self) {
        self.lock().clear();
    }

    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// 在册条数。
    pub fn len(&self) -> usize {
        self.lock().len()
    }
}
