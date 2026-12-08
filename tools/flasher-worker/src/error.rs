use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug)]
pub enum WorkerError {
    Cancelled(String),
    Message(String),
}

impl WorkerError {
    pub fn msg(s: impl Into<String>) -> Self {
        Self::Message(s.into())
    }

    pub fn cancelled(s: impl Into<String>) -> Self {
        Self::Cancelled(s.into())
    }

    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled(_))
    }
}

impl fmt::Display for WorkerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled(s) | Self::Message(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for WorkerError {}

impl From<io::Error> for WorkerError {
    fn from(err: io::Error) -> Self {
        Self::Message(err.to_string())
    }
}

impl From<serde_json::Error> for WorkerError {
    fn from(err: serde_json::Error) -> Self {
        Self::Message(err.to_string())
    }
}

impl From<fastzip::ZipError> for WorkerError {
    fn from(err: fastzip::ZipError) -> Self {
        match err {
            fastzip::ZipError::Cancelled => Self::Cancelled("Task cancelled.".into()),
            fastzip::ZipError::Io(e) => Self::Message(e.to_string()),
            fastzip::ZipError::Message(m) => Self::Message(m),
        }
    }
}

pub type Result<T> = std::result::Result<T, WorkerError>;

#[derive(Clone, Default)]
pub struct CancelToken {
    marker: Option<PathBuf>,
    flag: Arc<AtomicBool>,
}

impl CancelToken {
    pub fn new(marker: Option<PathBuf>) -> Self {
        Self {
            marker,
            flag: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn marker_path(&self) -> Option<&Path> {
        self.marker.as_deref()
    }

    #[allow(dead_code)]
    pub fn trigger(&self) {
        self.flag.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        if self.flag.load(Ordering::Relaxed) {
            return true;
        }
        if let Some(path) = &self.marker
            && path.exists()
        {
            self.flag.store(true, Ordering::Relaxed);
            return true;
        }
        false
    }

    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(WorkerError::cancelled("Task cancelled."))
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Default)]
pub struct Logger {
    log_file: Arc<Mutex<Option<File>>>,
}

impl Logger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn attach_log(&self, path: &Path) -> io::Result<()> {
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)?;
        let mut guard = self.log_file.lock().unwrap();
        *guard = Some(file);
        Ok(())
    }

    pub fn detach_log(&self) {
        let mut guard = self.log_file.lock().unwrap();
        if let Some(mut f) = guard.take() {
            let _ = f.flush();
        }
    }

    pub fn print_raw(&self, text: &str) {
        let mut stdout = io::stdout().lock();
        let _ = stdout.write_all(text.as_bytes());
        let _ = stdout.flush();
        if let Ok(mut guard) = self.log_file.lock()
            && let Some(file) = guard.as_mut()
        {
            let _ = file.write_all(text.as_bytes());
            let _ = file.flush();
        }
    }

    pub fn println(&self, line: &str) {
        let mut buf = String::with_capacity(line.len() + 1);
        buf.push_str(line);
        buf.push('\n');
        self.print_raw(&buf);
    }
}

pub fn disk_free_bytes(path: &Path) -> Result<u64> {
    let probe = if path.exists() {
        path.to_path_buf()
    } else {
        path.parent()
            .filter(|p| p.exists())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    };

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

        let wide: Vec<u16> = probe
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut free_bytes: u64 = 0;
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut free_bytes as *mut u64,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(WorkerError::from(io::Error::last_os_error()));
        }
        Ok(free_bytes)
    }

    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let c_path = CString::new(probe.as_os_str().as_bytes())
            .map_err(|e| WorkerError::msg(e.to_string()))?;
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
        if rc != 0 {
            return Err(WorkerError::from(io::Error::last_os_error()));
        }
        Ok(stat.f_bavail as u64 * stat.f_frsize as u64)
    }
}

pub fn copy_chunked(src: &Path, dst: &Path, cancel: &CancelToken) -> Result<()> {
    let mut reader = File::open(src)?;
    let mut writer = File::create(dst)?;
    let mut buf = vec![0u8; 4 * 1024 * 1024];
    loop {
        cancel.check()?;
        let n = io::Read::read(&mut reader, &mut buf)?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n])?;
    }
    writer.flush()?;
    drop(writer);
    let _ = fs::set_permissions(dst, fs::metadata(src)?.permissions());
    Ok(())
}

pub fn sha256_file(path: &Path, cancel: &CancelToken) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 4 * 1024 * 1024];
    loop {
        cancel.check()?;
        let n = io::Read::read(&mut file, &mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

pub fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub fn remove_dir_all_if_exists(path: &Path) -> io::Result<()> {
    if path.exists() {
        fs::remove_dir_all(path)?;
    }
    Ok(())
}

pub fn canonicalize_clean(path: &Path) -> PathBuf {
    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        let s = canon.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{stripped}"));
        }
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    canon
}

pub fn replace_file(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        if dst.exists() {
            let _ = fs::remove_file(dst);
        }
    }
    fs::rename(src, dst)
}
