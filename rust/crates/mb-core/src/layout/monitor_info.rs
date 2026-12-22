use serde::{Deserialize, Serialize};

/// Where a monitor sits on the shared desktop (C# `Placement`). Other layout types come with the layout task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Placement {
    pub key: String,
    pub x: i32,
    pub y: i32,
}

/// A physical monitor as its own PC sees it (C# `MonitorInfo`). Sizes and OS coordinates are physical pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct MonitorInfo {
    pub pc_id: String,
    pub device_name: String,
    pub width: i32,
    pub height: i32,
    pub os_x: i32,
    pub os_y: i32,
    pub scale: f64,
}

impl MonitorInfo {
    pub fn key(&self) -> String {
        format!("{}/{}", self.pc_id, self.device_name)
    }
}
