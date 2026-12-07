mod avb;
mod backend;
mod bloat;
mod error;
mod http;
mod layout;
mod ota_catalog;
mod payload;
mod pipeline;
mod remote_zip;
mod selftest;
#[cfg(test)]
mod tests;
mod updates;
mod zip_read;

use std::env;
use std::path::{Path, PathBuf};
use std::process;

use backend::{WorkerArgs, build, check_environment, download_bloat, download_ota};
use error::{Logger, WorkerError};
use http::init_tls_and_encoding;
use layout::Catalog;
use selftest::run_self_test;

fn resolve_root() -> PathBuf {
    if let Ok(exe) = env::current_exe()
        && let Some(parent) = exe.parent()
        && parent.join(".github/workflows/build_tools.yml").is_file()
    {
        return parent.to_path_buf();
    }
    env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn configure_path(root: &Path) {
    let mut additions = Vec::new();
    for name in ["github", "aria2"] {
        let dir = root.join("tools").join(name);
        if dir.is_dir() {
            additions.push(dir);
        }
    }
    if !additions.is_empty() {
        let current = env::var_os("PATH").unwrap_or_default();
        let existing: Vec<PathBuf> = env::split_paths(&current).collect();
        additions.extend(existing);
        if let Ok(joined) = env::join_paths(additions) {
            unsafe {
                env::set_var("PATH", joined);
            }
        }
    }
}

fn parse_worker_args(raw: &[String], root: &Path) -> Result<WorkerArgs, String> {
    let mut args = WorkerArgs::default_with_root(root);
    let mut i = 0;
    while i < raw.len() {
        match raw[i].as_str() {
            "--repo" => {
                i += 1;
                args.repo = PathBuf::from(raw.get(i).ok_or("--repo requires a value")?);
            }
            "--check" => args.check = true,
            "--self-test" => args.self_test = true,
            "--download-bloat" => args.download_bloat = true,
            "--download-ota" => args.download_ota = true,
            "--download-role" => {
                i += 1;
                let v = raw.get(i).ok_or("--download-role requires a value")?;
                if !matches!(v.as_str(), "ota" | "base") {
                    return Err(format!("invalid --download-role choice: {v}"));
                }
                args.download_role = v.clone();
            }
            "--download-path" => {
                i += 1;
                args.download_path = raw.get(i).ok_or("--download-path requires a value")?.clone();
            }
            "--ota-catalog-id" => {
                i += 1;
                args.ota_catalog_id = raw.get(i).ok_or("--ota-catalog-id requires a value")?.clone();
            }
            "--base-catalog-id" => {
                i += 1;
                args.base_catalog_id = raw.get(i).ok_or("--base-catalog-id requires a value")?.clone();
            }
            "--bloat-dir" => {
                i += 1;
                args.bloat_dir = raw.get(i).ok_or("--bloat-dir requires a value")?.clone();
            }
            "--device" => {
                i += 1;
                args.device = raw.get(i).ok_or("--device requires a value")?.clone();
            }
            "--kind" => {
                i += 1;
                args.kind = raw.get(i).ok_or("--kind requires a value")?.clone();
            }
            "--region" => {
                i += 1;
                args.region = raw.get(i).ok_or("--region requires a value")?.clone();
            }
            "--ota" => {
                i += 1;
                args.ota = raw.get(i).ok_or("--ota requires a value")?.clone();
            }
            "--base" => {
                i += 1;
                args.base = raw.get(i).ok_or("--base requires a value")?.clone();
            }
            "--output" => {
                i += 1;
                args.output = PathBuf::from(raw.get(i).ok_or("--output requires a value")?);
            }
            "--no-zip" => args.no_zip = true,
            "--vulnerable-abl" => {
                if args.vulnerable_abl == Some(false) {
                    return Err(String::from(
                        "--vulnerable-abl is mutually exclusive with --stock-abl",
                    ));
                }
                args.vulnerable_abl = Some(true);
            }
            "--stock-abl" => {
                if args.vulnerable_abl == Some(true) {
                    return Err(String::from(
                        "--stock-abl is mutually exclusive with --vulnerable-abl",
                    ));
                }
                args.vulnerable_abl = Some(false);
            }
            "--cancel" => {
                i += 1;
                args.cancel = Some(PathBuf::from(raw.get(i).ok_or("--cancel requires a value")?));
            }
            other => return Err(format!("unrecognized arguments: {other}")),
        }
        i += 1;
    }
    Ok(args)
}

fn main() {
    init_tls_and_encoding();
    let root = resolve_root();
    configure_path(&root);

    let argv: Vec<String> = env::args().skip(1).collect();
    if argv.first().map(String::as_str) == Some("--helper") {
        let Some(helper) = argv.get(1).map(String::as_str) else {
            eprintln!("Unknown worker helper");
            process::exit(2);
        };
        let rest = &argv[2..];
        let code = match helper {
            "materialize" => bloat::run_materialize_cli(&root, rest),
            "avbtool" => avb::run_avbtool_cli(rest),
            _ => {
                eprintln!("Unknown worker helper");
                2
            }
        };
        process::exit(code);
    }

    let args = match parse_worker_args(&argv, &root) {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("error: {msg}");
            process::exit(2);
        }
    };

    let logger = Logger::new();
    let res = (|| -> error::Result<()> {
        if args.check {
            check_environment(&args.repo, &logger)?;
            let cat = Catalog::load(&args.repo)?;
            logger.println(&format!(
                "{} supported workflow combinations.",
                cat.builders.len()
            ));
        } else if args.download_bloat {
            if args.bloat_dir.is_empty() {
                return Err(WorkerError::msg("Choose a bloat download folder."));
            }
            download_bloat(&root, &args, &logger)?;
        } else if args.download_ota {
            if args.download_path.is_empty() {
                return Err(WorkerError::msg(
                    "Choose an OTA download destination.",
                ));
            }
            download_ota(&root, &args, &logger)?;
        } else if args.self_test {
            run_self_test(&root, &args, &logger)?;
        } else {
            build(&root, &args, &logger)?;
        }
        Ok(())
    })();

    match res {
        Ok(()) => {}
        Err(WorkerError::Cancelled(msg)) => {
            logger.println(&msg);
            process::exit(130);
        }
        Err(WorkerError::Message(msg)) => {
            logger.println(&format!("ERROR: {msg}"));
            process::exit(1);
        }
    }
}
