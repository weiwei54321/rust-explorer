//! 右下角拼圖裡的內建插件：每一項都能單獨開關。

use crate::theme::g;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plugin {
    QuickLook,
    Palette,
    Shelf,
    Tags,
    BatchRename,
    FolderSize,
    DiskMap,
    Duplicates,
    Checksum,
    RestoreTabs,
    ContentSearch,
}

/// 插件開的視窗
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Palette,
    BatchRename,
    DiskMap,
    Duplicates,
    Checksum,
}

impl Plugin {
    pub const ALL: [Plugin; 11] = [
        Plugin::QuickLook,
        Plugin::Palette,
        Plugin::Shelf,
        Plugin::Tags,
        Plugin::BatchRename,
        Plugin::FolderSize,
        Plugin::DiskMap,
        Plugin::Duplicates,
        Plugin::Checksum,
        Plugin::RestoreTabs,
        Plugin::ContentSearch,
    ];

    /// 設定檔裡的名稱，不可更動
    pub fn id(self) -> &'static str {
        match self {
            Plugin::QuickLook => "quicklook",
            Plugin::Palette => "palette",
            Plugin::Shelf => "shelf",
            Plugin::Tags => "tags",
            Plugin::BatchRename => "batch_rename",
            Plugin::FolderSize => "folder_size",
            Plugin::DiskMap => "disk_map",
            Plugin::Duplicates => "duplicates",
            Plugin::Checksum => "checksum",
            Plugin::RestoreTabs => "restore_tabs",
            Plugin::ContentSearch => "content_search",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Plugin::QuickLook => tr!("快速預覽"),
            Plugin::Palette => tr!("命令面板"),
            Plugin::Shelf => tr!("暫存籃"),
            Plugin::Tags => tr!("顏色標籤"),
            Plugin::BatchRename => tr!("批次重新命名"),
            Plugin::FolderSize => tr!("資料夾大小"),
            Plugin::DiskMap => tr!("空間分析"),
            Plugin::Duplicates => tr!("尋找重複檔案"),
            Plugin::Checksum => tr!("檔案雜湊值"),
            Plugin::RestoreTabs => tr!("還原上次的分頁"),
            Plugin::ContentSearch => tr!("搜尋檔案內容"),
        }
    }

    pub fn about(self) -> &'static str {
        match self {
            Plugin::QuickLook => tr!("選取檔案後按空白鍵，不開程式就看內容"),
            Plugin::Palette => tr!("Ctrl+Shift+P，打幾個字就能執行指令"),
            Plugin::Shelf => tr!("從各處收集檔案，再一次複製或移動"),
            Plugin::Tags => tr!("右鍵替檔案和資料夾標上顏色"),
            Plugin::BatchRename => tr!("選取多個項目，一次取代文字或編號"),
            Plugin::FolderSize => tr!("「大小」欄位也列出資料夾（會讀取子資料夾）"),
            Plugin::DiskMap => tr!("用方塊圖看是什麼佔用了空間"),
            Plugin::Duplicates => tr!("比對內容，找出目前資料夾裡的重複檔案"),
            Plugin::Checksum => tr!("計算 MD5、SHA-1、SHA-256 並比對"),
            Plugin::RestoreTabs => tr!("啟動時開啟上次關閉時的所有分頁"),
            Plugin::ContentSearch => tr!("搜尋時也找文字檔裡面的字（會讀取檔案）"),
        }
    }

    pub fn glyph(self) -> &'static str {
        match self {
            Plugin::QuickLook => g::EYE,
            Plugin::Palette => g::SEARCH,
            Plugin::Shelf => g::SHELF,
            Plugin::Tags => g::TAG,
            Plugin::BatchRename => g::RENAME,
            Plugin::FolderSize => g::FOLDER,
            Plugin::DiskMap => g::TILES,
            Plugin::Duplicates => g::COPY,
            Plugin::Checksum => g::SHIELD,
            Plugin::RestoreTabs => g::CLOCK,
            Plugin::ContentSearch => g::FILE,
        }
    }

    /// 可以從拼圖選單直接打開的視窗
    pub fn tool(self) -> Option<Tool> {
        match self {
            Plugin::Palette => Some(Tool::Palette),
            Plugin::BatchRename => Some(Tool::BatchRename),
            Plugin::DiskMap => Some(Tool::DiskMap),
            Plugin::Duplicates => Some(Tool::Duplicates),
            Plugin::Checksum => Some(Tool::Checksum),
            _ => None,
        }
    }

    /// 會一直讀磁碟，或會改變啟動行為的，要使用者自己打開
    fn default_on(self) -> bool {
        !matches!(self, Plugin::FolderSize | Plugin::RestoreTabs | Plugin::ContentSearch)
    }
}

impl Tool {
    pub fn plugin(self) -> Plugin {
        Plugin::ALL.into_iter().find(|p| p.tool() == Some(self)).unwrap_or(Plugin::Palette)
    }
}

/// 哪些插件是開啟的。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plugins(u32);

impl Default for Plugins {
    fn default() -> Self {
        let mut p = Plugins(0);
        Plugin::ALL.into_iter().for_each(|x| p.set(x, x.default_on()));
        p
    }
}

impl Plugins {
    pub fn on(self, p: Plugin) -> bool {
        self.0 >> p as u32 & 1 != 0
    }
    pub fn set(&mut self, p: Plugin, on: bool) {
        self.0 = self.0 & !(1 << p as u32) | u32::from(on) << p as u32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_are_independent() {
        let mut p = Plugins::default();
        assert!(p.on(Plugin::QuickLook) && !p.on(Plugin::FolderSize));
        p.set(Plugin::QuickLook, false);
        p.set(Plugin::FolderSize, true);
        assert!(!p.on(Plugin::QuickLook) && p.on(Plugin::FolderSize) && p.on(Plugin::Tags));
        for t in [Tool::Palette, Tool::BatchRename, Tool::DiskMap, Tool::Duplicates, Tool::Checksum] {
            assert_eq!(t.plugin().tool(), Some(t));
        }
    }
}
