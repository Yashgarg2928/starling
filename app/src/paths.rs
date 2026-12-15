//! Where Starling keeps its files. Default ~/.starling, override with STARLING_HOME.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

#[derive(Clone, Debug)]
pub struct Paths {
    pub root: PathBuf,
}

impl Paths {
    /// `home` comes from `--home` / STARLING_HOME; otherwise ~/.starling
    /// (on Windows, %USERPROFILE%\.starling).
    pub fn new(home: Option<PathBuf>) -> Result<Self> {
        let root = match home {
            Some(p) => p,
            None => home_dir()?.join(".starling"),
        };
        std::fs::create_dir_all(&root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).ok();
        }
        Ok(Self { root })
    }
    pub fn db(&self) -> PathBuf {
        self.root.join("starling.db")
    }
    pub fn key(&self) -> PathBuf {
        self.root.join("device.key")
    }
    /// Unix socket for the local API (macOS, Linux).
    pub fn socket(&self) -> PathBuf {
        self.root.join("d.sock")
    }
    /// Named pipe for the local API (Windows). Derived from the data folder,
    /// so two Starling homes on one machine never collide.
    #[allow(dead_code)]
    pub fn pipe_name(&self) -> String {
        // FNV-1a: stable across runs and builds (unlike std's hasher).
        let mut h: u64 = 0xcbf29ce484222325;
        for b in self.root.to_string_lossy().to_lowercase().bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        format!(r"\\.\pipe\starling-{h:016x}")
    }
    pub fn blobs(&self) -> PathBuf {
        self.root.join("blobs")
    }
    pub fn inbox(&self) -> PathBuf {
        self.root.join("inbox")
    }
    pub fn uploads(&self) -> PathBuf {
        self.root.join("uploads")
    }
    pub fn owner_token(&self) -> PathBuf {
        self.root.join("owner.token")
    }
    pub fn agent_token(&self, name: &str) -> PathBuf {
        self.root.join("agents").join(format!("{name}.token"))
    }
    pub fn log(&self) -> PathBuf {
        self.root.join("daemon.log")
    }
}

/// The user's home folder: $HOME on macOS/Linux, %USERPROFILE% on Windows.
pub fn home_dir() -> Result<PathBuf> {
    let v = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .context("can't find your home folder (HOME / USERPROFILE not set); pass --home <folder>")?;
    Ok(PathBuf::from(v))
}

/// Write a file readable only by this user.
/// (On Windows, files under your profile folder are already private to your account.)
pub fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Turn a file name from another device into one that is safe to save on any OS:
/// no folders, no characters Windows forbids, no reserved names like CON or NUL.
pub fn safe_file_name(name: &str) -> String {
    // Keep only the last path component, whichever separator the sender used.
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut out: String = base
        .chars()
        .map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c })
        .collect();
    // Windows drops trailing dots and spaces, which can turn "a." into "a".
    while out.ends_with('.') || out.ends_with(' ') {
        out.pop();
    }
    let stem = out.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1",
        "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.contains(&stem.as_str()) {
        out.insert(0, '_');
    }
    // Most file systems cap a name at 255 bytes.
    if out.len() > 200 {
        let ext = out.rsplit_once('.').map(|(_, e)| e.to_string()).filter(|e| e.len() <= 16);
        let mut cut = 200 - ext.as_ref().map_or(0, |e| e.len() + 1);
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        if let Some(e) = ext {
            out.push('.');
            out.push_str(&e);
        }
    }
    if out.is_empty() || out == "." || out == ".." { "file".to_string() } else { out }
}

#[cfg(test)]
mod tests {
    use super::safe_file_name as f;
    #[test]
    fn file_names() {
        assert_eq!(f("report.pdf"), "report.pdf");
        assert_eq!(f("../../etc/passwd"), "passwd");
        assert_eq!(f("C:\\Users\\x\\a.txt"), "a.txt");
        assert_eq!(f("notes: v2?.txt"), "notes_ v2_.txt");
        assert_eq!(f("con.txt"), "_con.txt");
        assert_eq!(f("NUL"), "_NUL");
        assert_eq!(f("trailing. "), "trailing");
        assert_eq!(f(".."), "file");
        assert_eq!(f(""), "file");
        assert_eq!(f("tab\there"), "tab_here");
        let long = format!("{}.tar.gz", "a".repeat(300));
        let r = f(&long);
        assert!(r.len() <= 200 && r.ends_with(".gz"), "{r}");
        assert_eq!(f(&"é".repeat(150)).len() <= 200, true);
    }
}

pub fn new_token() -> String {
    hex::encode(rand::random::<[u8; 24]>())
}
