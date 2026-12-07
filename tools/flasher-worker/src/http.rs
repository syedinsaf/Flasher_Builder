use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use regex::Regex;
use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use url::Url;

use crate::error::{CancelToken, Logger, Result, WorkerError, sha256_file};

#[allow(deprecated)]
pub fn init_tls_and_encoding() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

pub fn build_agent(follow_redirects: bool, timeout_secs: u64) -> Agent {
    let tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .root_certs(RootCerts::WebPki)
        .build();
    let max_redirects = if follow_redirects { 10 } else { 0 };
    let config = Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(Duration::from_secs(timeout_secs)))
        .max_redirects(max_redirects)
        .http_status_as_error(false)
        .build();
    Agent::new_with_config(config)
}

pub fn redact_output(text: &str) -> String {
    static URL_RE: OnceLock<Regex> = OnceLock::new();
    let re = URL_RE.get_or_init(|| Regex::new(r#"https?://[^\s<>\"\]]+"#).unwrap());
    re.replace_all(text, |caps: &regex::Captures<'_>| {
        let raw = caps.get(0).map(|m| m.as_str()).unwrap_or("");
        match Url::parse(raw) {
            Ok(parsed) => {
                let scheme = parsed.scheme();
                let host = parsed.host_str().unwrap_or("");
                let path = parsed.path();
                if parsed.query().is_some() {
                    format!("{scheme}://{host}{path}?[redacted]")
                } else {
                    format!("{scheme}://{host}{path}")
                }
            }
            Err(_) => String::from("[download URL]"),
        }
    })
    .into_owned()
}

pub fn checked_call<T, F>(cancel: &CancelToken, func: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    cancel.check()?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(func());
    });
    loop {
        cancel.check()?;
        match rx.recv_timeout(Duration::from_millis(150)) {
            Ok(res) => {
                cancel.check()?;
                return res;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(WorkerError::msg("Background metadata request aborted."));
            }
        }
    }
}

pub fn which_binary(name: &str) -> Option<PathBuf> {
    let suffix = if cfg!(windows) { ".exe" } else { "" };
    let candidate = if name.ends_with(suffix) || suffix.is_empty() {
        OsString::from(name)
    } else {
        OsString::from(format!("{name}{suffix}"))
    };
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let full = dir.join(&candidate);
        if full.is_file() {
            return Some(full);
        }
        #[cfg(windows)]
        {
            let upper = dir.join(format!("{name}.EXE"));
            if upper.is_file() {
                return Some(upper);
            }
        }
    }
    None
}

pub fn executable(name: &str, root: &Path) -> Option<PathBuf> {
    let suffix = if cfg!(windows) { ".exe" } else { "" };
    let dir = if name == "aria2c" { "aria2" } else { "github" };
    let bundled = root.join("tools").join(dir).join(format!("{name}{suffix}"));
    if (name == "aria2c" || name == "gh") && bundled.is_file() {
        return Some(bundled);
    }
    which_binary(name)
}

pub fn release_url(repository: &str, tag: &str, name: &str) -> String {
    let encode_seg = |s: &str| -> String {
        let mut out = String::with_capacity(s.len());
        for &b in s.as_bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                out.push(b as char);
            } else {
                use std::fmt::Write as _;
                let _ = write!(out, "%{b:02X}");
            }
        }
        out
    };
    format!(
        "https://github.com/{repository}/releases/download/{}/{}",
        encode_seg(tag),
        encode_seg(name)
    )
}

pub fn resolve_release_url(
    url: &str,
    repository: &str,
    asset_id: u64,
    root: &Path,
    cancel: &CancelToken,
) -> Result<String> {
    let url_owned = url.to_string();
    let repo_owned = repository.to_string();
    let root_owned = root.to_path_buf();
    checked_call(cancel, move || {
        let agent = build_agent(false, 20);
        match agent
            .get(&url_owned)
            .header("User-Agent", "FlasherBuilder")
            .call()
        {
            Ok(resp) => {
                let code = resp.status().as_u16();
                if code != 404 {
                    return Ok(url_owned);
                }
            }
            Err(_) => return Ok(url_owned),
        }

        let Some(gh) = executable("gh", &root_owned) else {
            return Ok(url_owned);
        };
        let mut cmd = Command::new(gh);
        cmd.args(["auth", "token", "--hostname", "github.com"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("GH_PROMPT_DISABLED", "1");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let Ok(output) = cmd.output() else {
            return Ok(url_owned);
        };
        if !output.status.success() {
            return Ok(url_owned);
        }
        let token = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if token.is_empty() || token.bytes().any(|b| !(33..=126).contains(&b)) {
            return Ok(url_owned);
        }

        let api_url = format!("https://api.github.com/repos/{repo_owned}/releases/assets/{asset_id}");
        let resp = agent
            .get(&api_url)
            .header("User-Agent", "FlasherBuilder")
            .header("Accept", "application/octet-stream")
            .header("Authorization", &format!("Bearer {token}"))
            .call()
            .map_err(|_| WorkerError::msg("Could not resolve the release download. Check your connection."))?;
        let code = resp.status().as_u16();
        if matches!(code, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok())
                && Url::parse(loc).map(|u| u.scheme() == "https").unwrap_or(false)
            {
                return Ok(loc.to_string());
            }
            return Err(WorkerError::msg(
                "Release asset unavailable. Check repository access and try again.",
            ));
        }
        if (200..300).contains(&code) {
            return Err(WorkerError::msg(
                "The release service did not provide a download redirect.",
            ));
        }
        Err(WorkerError::msg(
            "Release asset unavailable. Check repository access and try again.",
        ))
    })
}

pub fn terminate_child_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let mut kill_cmd = Command::new("taskkill");
        kill_cmd
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        {
            use std::os::windows::process::CommandExt;
            kill_cmd.creation_flags(0x0800_0000);
        }
        let _ = kill_cmd.status();
        let _ = child.kill();
        let _ = child.wait();
    }
    #[cfg(unix)]
    {
        let pid = child.id() as libc::pid_t;
        unsafe {
            libc::killpg(pid, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
        let _ = child.wait();
    }
}

pub fn run_command(
    program: &Path,
    args: &[String],
    cwd: Option<&Path>,
    extra_env: &[(&str, &str)],
    cancel: &CancelToken,
    logger: &Logger,
) -> Result<()> {
    cancel.check()?;
    let (pipe_reader, pipe_writer) = std::io::pipe()?;
    let pipe_writer_err = pipe_writer.try_clone()?;

    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(pipe_writer))
        .stderr(Stdio::from(pipe_writer_err));
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0000_0200 | 0x0800_0000); // CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let name = program
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| program.display().to_string());

    let mut child = cmd
        .spawn()
        .map_err(|e| WorkerError::msg(format!("Could not start {name}: {e}")))?;
    drop(cmd);

    let (tx, rx) = mpsc::channel::<Option<String>>();
    let reader_handle = thread::spawn(move || {
        let mut reader = BufReader::new(pipe_reader);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buf).into_owned();
                    let _ = tx.send(Some(line));
                }
            }
        }
        let _ = tx.send(None);
    });

    let run_res = (|| -> Result<()> {
        let mut ended = false;
        while !ended || child.try_wait()?.is_none() {
            cancel.check()?;
            match rx.recv_timeout(Duration::from_millis(150)) {
                Ok(Some(line)) => logger.print_raw(&redact_output(&line)),
                Ok(None) => ended = true,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => ended = true,
            }
        }
        cancel.check()?;
        let status = child.wait()?;
        if !status.success() {
            let code = status.code().unwrap_or(1);
            return Err(WorkerError::msg(format!(
                "{name} failed (exit {code}). See the log above."
            )));
        }
        Ok(())
    })();

    if child.try_wait().ok().flatten().is_none() {
        terminate_child_tree(&mut child);
    }
    let _ = reader_handle.join();
    run_res
}

pub type UrlResolver<'a> = &'a dyn Fn(&str) -> Result<String>;
pub type FileVerifier<'a> = &'a dyn Fn(&Path) -> bool;

pub struct DownloadOptions<'a> {
    pub root: &'a Path,
    pub headers: &'a [String],
    pub cancel: &'a CancelToken,
    pub logger: &'a Logger,
    pub checksum: Option<&'a str>,
    pub expected_bytes: Option<u64>,
    pub resolve: Option<UrlResolver<'a>>,
    pub verify: Option<FileVerifier<'a>>,
}

pub fn download_url(url: &str, destination: &Path, opts: DownloadOptions<'_>) -> Result<String> {
    let dest = if destination.is_absolute() {
        destination.to_path_buf()
    } else {
        env::current_dir()?.join(destination)
    };
    if dest.exists() {
        return Err(WorkerError::msg("Download temporary file already exists."));
    }
    let parsed = Url::parse(url).map_err(|_| WorkerError::msg("Only HTTP and HTTPS downloads are supported."))?;
    if !matches!(parsed.scheme(), "http" | "https") || url.contains('\r') || url.contains('\n') {
        return Err(WorkerError::msg("Only HTTP and HTTPS downloads are supported."));
    }
    if opts.headers.iter().any(|h| h.contains('\r') || h.contains('\n')) {
        return Err(WorkerError::msg("Invalid download header."));
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }

    let aria = executable("aria2c", opts.root);
    let curl = executable("curl", opts.root);
    let aria2_control = PathBuf::from(format!("{}.aria2", dest.display()));

    let mut errors = Vec::new();
    let mut complete = false;

    let engines = [("aria2c", aria), ("curl", curl)];
    let result = (|| -> Result<String> {
        for (name, maybe_bin) in &engines {
            opts.cancel.check()?;
            let Some(binary) = maybe_bin else {
                continue;
            };
            let attempt = (|| -> Result<()> {
                let address = match opts.resolve {
                    Some(resolver) => resolver(url)?,
                    None => url.to_string(),
                };
                let parsed_addr = Url::parse(&address)
                    .map_err(|_| WorkerError::msg("The download service returned an invalid URL."))?;
                if !matches!(parsed_addr.scheme(), "http" | "https")
                    || address.contains('\r')
                    || address.contains('\n')
                {
                    return Err(WorkerError::msg("The download service returned an invalid URL."));
                }
                let mut cmd_args: Vec<String> = Vec::new();
                if *name == "aria2c" {
                    opts.logger.println("Downloading with aria2c · up to 8 connections");
                    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
                    let out_name = dest
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| String::from("download.part"));
                    cmd_args.extend(
                        [
                            "--no-conf=true",
                            "-x8",
                            "-s8",
                            "-j1",
                            "--min-split-size=1M",
                            "--file-allocation=none",
                            "--auto-file-renaming=false",
                            "--allow-overwrite=true",
                            "--content-disposition=false",
                            "--no-netrc=true",
                            "--follow-torrent=false",
                            "--follow-metalink=false",
                            "--max-tries=3",
                            "--retry-wait=2",
                            "--connect-timeout=20",
                            "--timeout=120",
                            "--lowest-speed-limit=1024",
                            "--summary-interval=2",
                            "--console-log-level=warn",
                            "--download-result=hide",
                            "--enable-color=false",
                        ]
                        .into_iter()
                        .map(String::from),
                    );
                    cmd_args.push(format!("--dir={}", parent.display()));
                    cmd_args.push(format!("--out={out_name}"));
                    for h in opts.headers {
                        cmd_args.push(format!("--header={h}"));
                    }
                } else {
                    if errors.is_empty() {
                        opts.logger.println("Downloading with curl");
                    } else {
                        opts.logger.println("Downloading with curl · aria2c fallback");
                    }
                    cmd_args.extend(
                        [
                            "--disable",
                            "--location",
                            "--fail",
                            "--retry",
                            "3",
                            "--retry-delay",
                            "2",
                            "--connect-timeout",
                            "20",
                            "--speed-limit",
                            "1024",
                            "--speed-time",
                            "120",
                            "--proto",
                            "=https,http",
                            "--proto-redir",
                            "=https,http",
                            "--output",
                        ]
                        .into_iter()
                        .map(String::from),
                    );
                    cmd_args.push(dest.display().to_string());
                    for h in opts.headers {
                        cmd_args.push(String::from("--header"));
                        cmd_args.push(h.clone());
                    }
                }
                cmd_args.push(address);
                run_command(binary, &cmd_args, None, &[], opts.cancel, opts.logger)?;
                if !dest.is_file() {
                    return Err(WorkerError::msg(
                        "The downloader did not create its output file.",
                    ));
                }
                if let Some(expected) = opts.expected_bytes
                    && fs::metadata(&dest)?.len() != expected
                {
                    return Err(WorkerError::msg("Downloaded file size mismatch."));
                }
                if let Some(expected_sha) = opts.checksum {
                    let got = sha256_file(&dest, opts.cancel)?;
                    if got != expected_sha {
                        return Err(WorkerError::msg("Downloaded file SHA-256 mismatch."));
                    }
                }
                if let Some(verifier) = opts.verify
                    && !verifier(&dest)
                {
                    return Err(WorkerError::msg("Downloaded content failed validation."));
                }
                Ok(())
            })();

            match attempt {
                Ok(()) => {
                    complete = true;
                    return Ok((*name).to_string());
                }
                Err(e) if e.is_cancelled() => return Err(e),
                Err(e) => {
                    errors.push(e.to_string());
                    let _ = fs::remove_file(&dest);
                    let _ = fs::remove_file(&aria2_control);
                    if *name == "aria2c" {
                        opts.logger.println("aria2c could not finish; trying curl…");
                    }
                }
            }
        }
        if errors.is_empty() {
            Err(WorkerError::msg(
                "Download failed. Neither aria2c nor curl is available.",
            ))
        } else {
            Err(WorkerError::msg(format!(
                "Download failed. {}",
                errors.join(" ")
            )))
        }
    })();

    let _ = fs::remove_file(&aria2_control);
    if !complete {
        let _ = fs::remove_file(&dest);
    }
    result
}
