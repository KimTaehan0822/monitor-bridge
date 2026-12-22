use serde::{Deserialize, Serialize};

/// Where a monitor sits on the shared desktop (C# `Placement`). Other layout types come with the layout task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Placement {
    pub key: String,
    pub x: i32,
    pub y: i32,
}
