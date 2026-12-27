//! 文字檔：哪些副檔名算文字，以及猜編碼解成字串。快速預覽、詳細資料窗格和搜尋檔案內容共用。

use windows::Win32::Globalization::{CP_ACP, MB_ERR_INVALID_CHARS, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};

/// 依副檔名（或幾個常見的沒有副檔名的檔名）判斷是不是文字檔。
pub fn is_text_ext(ext: &str, name: &str) -> bool {
    const EXTS: &[&str] = &[
        "txt", "md", "markdown", "rst", "log", "rs", "py", "pyw", "js", "mjs", "cjs", "jsx", "ts", "tsx", "json",
        "jsonc", "jsonl", "toml", "yaml", "yml", "ini", "cfg", "conf", "env", "xml", "html", "htm", "css", "scss",
        "less", "svg", "c", "h", "cpp", "cc", "cxx", "hpp", "cs", "java", "kt", "go", "rb", "php", "lua", "pl", "r",
        "swift", "dart", "sql", "sh", "bash", "ps1", "psm1", "bat", "cmd", "vbs", "reg", "csv", "tsv", "srt", "vtt",
        "ass", "tex", "vue", "svelte", "gradle", "cmake", "lock", "diff", "patch", "inf", "gitignore", "editorconfig",
    ];
    EXTS.contains(&ext) || matches!(name, ".gitignore" | ".env" | ".editorconfig" | "Makefile" | "Dockerfile" | "LICENSE")
}

/// 依序嘗試 BOM、UTF-8、無 BOM 的 UTF-16、Big5、系統字碼頁。`cut` = 檔案只讀了前段，結尾可能斷在字元中間。
pub fn decode_text(b: &[u8], cut: bool) -> Option<String> {
    if let Some(r) = b.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        return Some(String::from_utf8_lossy(r).into_owned());
    }
    let utf16 = |b: &[u8], conv: fn([u8; 2]) -> u16| {
        let v: Vec<u16> = b.chunks_exact(2).map(|c| conv([c[0], c[1]])).collect();
        String::from_utf16_lossy(&v)
    };
    if let Some(r) = b.strip_prefix(&[0xff, 0xfe]) {
        return Some(utf16(r, u16::from_le_bytes));
    }
    if let Some(r) = b.strip_prefix(&[0xfe, 0xff]) {
        return Some(utf16(r, u16::from_be_bytes));
    }
    if b.contains(&0) {
        // 西文 UTF-16 的零位元組幾乎都落在同一側；否則視為二進位檔
        let odd = b.iter().skip(1).step_by(2).filter(|&&c| c == 0).count();
        let even = b.iter().step_by(2).filter(|&&c| c == 0).count();
        let half = b.len() / 2;
        return if odd * 10 > half * 4 && even * 20 < half {
            Some(utf16(b, u16::from_le_bytes))
        } else if even * 10 > half * 4 && odd * 20 < half {
            Some(utf16(b, u16::from_be_bytes))
        } else {
            None
        };
    }
    match std::str::from_utf8(b) {
        Ok(s) => return Some(s.to_owned()),
        // 只有最後一個字元不完整
        Err(e) if cut && e.error_len().is_none() => {
            return Some(String::from_utf8_lossy(&b[..e.valid_up_to()]).into_owned());
        }
        Err(_) => {}
    }
    let strict = |b: &[u8]| code_page(b, 950, MB_ERR_INVALID_CHARS);
    strict(b)
        .or_else(|| if cut { strict(&b[..b.len() - 1]) } else { None })
        .or_else(|| code_page(b, CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0)))
}

fn code_page(b: &[u8], cp: u32, flags: MULTI_BYTE_TO_WIDE_CHAR_FLAGS) -> Option<String> {
    if b.is_empty() {
        return Some(String::new());
    }
    unsafe {
        let n = MultiByteToWideChar(cp, flags, b, None);
        if n <= 0 {
            return None;
        }
        let mut w = vec![0u16; n as usize];
        let n = MultiByteToWideChar(cp, flags, b, Some(&mut w));
        (n > 0).then(|| String::from_utf16_lossy(&w[..n as usize]))
    }
}
