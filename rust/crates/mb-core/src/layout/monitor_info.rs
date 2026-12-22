use serde::{Deserialize, Serialize};

/// Where a monitor sits on the shared desktop (C# `Placement`). 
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VPoint {
    pub x: i32,
    pub y: i32,
}

pub fn vp(x: i32, y: i32) -> VPoint {
    VPoint { x, y }
}

/// A monitor placed on the virtual desktop (C# `PlacedMonitor`); equality is by value like the C# record.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedMonitor {
    pub info: MonitorInfo,
    pub x: i32,
    pub y: i32,
}

impl PlacedMonitor {
    pub fn right(&self) -> i32 {
        self.x + self.info.width
    }
    pub fn bottom(&self) -> i32 {
        self.y + self.info.height
    }
    pub fn contains(&self, p: VPoint) -> bool {
        p.x >= self.x && p.x < self.right() && p.y >= self.y && p.y < self.bottom()
    }
    pub fn center(&self) -> VPoint {
        vp(self.x + self.info.width / 2, self.y + self.info.height / 2)
    }
}
