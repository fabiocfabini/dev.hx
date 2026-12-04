//! Small shared helpers: FNV hashing, tar payloads, theme-sync mode.

/// FNV-1a over byte chunks (chunks separated by a zero byte).
pub fn fnv(parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for part in parts {
        for b in part.iter().chain(std::iter::once(&0u8)) {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    h
}

pub fn hex16(h: u64) -> String {
    format!("{h:016x}")
}

/// Stable id for a workspace root (state file names, labels).
pub fn workspace_id(root: &std::path::Path) -> String {
    hex16(fnv(&[root.as_os_str().as_encoded_bytes()]))
}

/// Which host themes to mirror.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SyncThemes {
    #[default]
    Current,
    All,
}

/// A file to place in a tar payload.
pub struct Entry {
    pub path: String,
    pub data: Vec<u8>,
    pub mode: u32,
}

impl Entry {
    pub fn text(path: &str, data: &str, mode: u32) -> Self {
        Self {
            path: path.to_string(),
            data: data.as_bytes().to_vec(),
            mode,
        }
    }
}

/// An uncompressed tar archive in memory.
pub fn tar(entries: &[Entry]) -> std::io::Result<Vec<u8>> {
    let mut builder = tar::Builder::new(Vec::new());
    for e in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(e.data.len() as u64);
        header.set_mode(e.mode);
        header.set_mtime(0);
        header.set_cksum();
        builder.append_data(&mut header, &e.path, e.data.as_slice())?;
    }
    builder.into_inner()
}
