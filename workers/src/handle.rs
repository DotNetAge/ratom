//! 子会话句柄：**本包自己的类型**，不是内核类型。
//!
//! 内核只知道 `SessionId`。句柄里装什么由宿主决定——可以就是一个会话 id，也可以是
//! 宿主自己的进程/任务句柄。包因此不必把内核的 id 概念带进宿主的实现里，模型看到的
//! 也只是一串字符串。

use std::fmt;

use serde::{Deserialize, Serialize};

/// 一条已起的子会话的句柄。
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AgentHandle(String);

impl AgentHandle {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// 句柄的字符串形态：回执文案里给人看、给模型抄。
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Display for AgentHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for AgentHandle {
    fn from(id: &str) -> Self {
        Self(id.to_string())
    }
}

impl From<String> for AgentHandle {
    fn from(id: String) -> Self {
        Self(id)
    }
}
