//! File name safety: names come from other people and can be hostile.

/// Extensions that run code or can trick the OS into running code.
const RISKY: &[&str] = &[
    "exe", "com", "scr", "pif", "bat", "cmd", "ps1", "psm1", "vbs", "vbe", "js", "jse", "wsf",
    "wsh", "msi", "msp", "msix", "appx", "lnk", "url", "hta", "cpl", "jar", "reg", "dll", "sys",
    "inf", "scf", "chm", "iso", "img", "vhd", "vhdx", "sh", "bash", "run", "bin", "appimage",
    "desktop", "deb", "rpm", "py", "pl", "rb", "docm", "xlsm", "pptm",
];

const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

const MAX_LEN: usize = 200;

/// Characters that reorder text on screen and can disguise an extension,
/// e.g. `invoice\u{202E}fdp.exe` displays as `invoiceexe.pdf`.
pub fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{061C}')
}

/// Makes a name safe to create on Windows and Linux: no path parts, no
/// control or direction-override characters, no reserved names.
pub fn sanitize_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut clean: String = base
        .chars()
        .filter(|c| !c.is_control() && !is_bidi_control(*c))
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    // Windows silently drops trailing dots and spaces, which can change the extension.
    clean = clean
        .trim_matches(|c: char| c == ' ' || c == '.')
        .to_string();
    let stem = clean.split('.').next().unwrap_or("").to_ascii_uppercase();
    if RESERVED.contains(&stem.as_str()) {
        clean.insert(0, '_');
    }
    if clean.len() > MAX_LEN {
        let keep_ext = clean
            .rfind('.')
            .map(|i| clean[i..].to_string())
            .filter(|e| e.len() < 16);
        let ext = keep_ext.unwrap_or_default();
        let mut cut = MAX_LEN - ext.len();
        while !clean.is_char_boundary(cut) {
            cut -= 1;
        }
        clean = format!("{}{ext}", &clean[..cut]);
    }
    if clean.is_empty() {
        "file".into()
    } else {
        clean
    }
}

/// True if any extension in the name is risky, catching `photo.jpg.exe` and
/// `setup.exe.txt` style tricks alike.
pub fn is_risky(name: &str) -> bool {
    let clean = sanitize_filename(name).to_ascii_lowercase();
    clean.split('.').skip(1).any(|ext| RISKY.contains(&ext))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_paths_and_dangerous_chars() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename("C:\\Windows\\evil.dll"), "evil.dll");
        assert_eq!(sanitize_filename("a<b>c:d|e?.txt"), "a_b_c_d_e_.txt");
        assert_eq!(
            sanitize_filename("invoice\u{202E}fdp.exe"),
            "invoicefdp.exe"
        );
        assert_eq!(sanitize_filename("note.txt. . "), "note.txt");
        assert_eq!(sanitize_filename("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_filename(""), "file");
        assert_eq!(sanitize_filename(".."), "file");
    }

    #[test]
    fn long_names_keep_extension() {
        let long = format!("{}.png", "a".repeat(500));
        let s = sanitize_filename(&long);
        assert!(s.len() <= MAX_LEN && s.ends_with(".png"));
    }

    #[test]
    fn detects_risky_types() {
        assert!(is_risky("photo.jpg.exe"));
        assert!(is_risky("Setup.EXE"));
        assert!(is_risky("invoice\u{202E}fdp.exe"));
        assert!(is_risky("run.sh"));
        assert!(!is_risky("song.flac"));
        assert!(!is_risky("exe"));
    }
}
