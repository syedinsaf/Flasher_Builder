use std::env;
use std::path::PathBuf;
use std::process;

use fastzip::{Config, ZipError, run};

fn parse_args() -> Result<Config, String> {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut positional = Vec::new();
    let mut level: u32 = 3;
    let mut threads: usize = 0;
    let mut cancel_file: Option<PathBuf> = None;
    let mut write_sha256 = true;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                return Err(String::from(
                    "Usage: fastzip <SOURCE_DIR> <DEST_ZIP> [--level 0..9] [--threads N] [--cancel PATH] [--no-sha256]",
                ));
            }
            "-V" | "--version" => {
                println!("fastzip {}", env!("CARGO_PKG_VERSION"));
                process::exit(0);
            }
            "--level" => {
                i += 1;
                let val = args.get(i).ok_or("--level requires a value")?;
                level = val
                    .parse::<u32>()
                    .map_err(|_| format!("Invalid --level value: {val}"))?;
                if level > 9 {
                    return Err(format!("--level must be between 0 and 9, got {level}"));
                }
            }
            "--threads" => {
                i += 1;
                let val = args.get(i).ok_or("--threads requires a value")?;
                threads = val
                    .parse::<usize>()
                    .map_err(|_| format!("Invalid --threads value: {val}"))?;
            }
            "--cancel" => {
                i += 1;
                let val = args.get(i).ok_or("--cancel requires a path")?;
                cancel_file = Some(PathBuf::from(val));
            }
            "--no-sha256" => {
                write_sha256 = false;
            }
            flag if flag.starts_with('-') => {
                return Err(format!("Unknown flag: {flag}"));
            }
            arg => positional.push(arg.to_string()),
        }
        i += 1;
    }

    if positional.len() != 2 {
        return Err(String::from(
            "Usage: fastzip <SOURCE_DIR> <DEST_ZIP> [--level 0..9] [--threads N] [--cancel PATH] [--no-sha256]",
        ));
    }

    Ok(Config {
        source_dir: PathBuf::from(&positional[0]),
        dest_zip: PathBuf::from(&positional[1]),
        level,
        threads,
        cancel_file,
        write_sha256,
    })
}

fn main() {
    let cfg = match parse_args() {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("{msg}");
            process::exit(2);
        }
    };

    match run(&cfg) {
        Ok(()) => {}
        Err(ZipError::Cancelled) => {
            eprintln!("Task cancelled.");
            process::exit(130);
        }
        Err(ZipError::Io(err)) => {
            eprintln!("fastzip I/O error: {err}");
            process::exit(1);
        }
        Err(ZipError::Message(msg)) => {
            eprintln!("fastzip error: {msg}");
            process::exit(1);
        }
    }
}
