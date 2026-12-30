//! ウィンドウの位置と大きさの保存。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// 位置、大きさ、最大化の状態
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placement {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub maximized: bool,
}

/// 保存先のパス
pub fn path(id: &str) -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map_or_else(std::env::temp_dir, PathBuf::from);
    base.join("tailpane").join(format!("{id}.toml"))
}

/// 前回の値の読み込み（なければ `None`）
pub fn load(path: &Path) -> Option<Placement> {
    toml::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// 値の保存
pub fn save(path: &Path, placement: &Placement) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(
        path,
        toml::to_string(placement).expect("数値と真偽値だけの表"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win_2_保存した値を読み戻す() {
        let path =
            std::env::temp_dir().join(format!("tailpane-placement-{}/x.toml", std::process::id()));
        let placement = Placement {
            left: -10,
            top: 20,
            right: 900,
            bottom: 700,
            maximized: true,
        };
        assert_eq!(load(&path), None);
        save(&path, &placement).unwrap();
        assert_eq!(load(&path), Some(placement));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
