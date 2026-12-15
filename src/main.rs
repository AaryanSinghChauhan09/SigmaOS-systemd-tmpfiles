#![forbid(unsafe_code)]
//! SigmaOS-systemd-tmpfiles — tmpfiles.d(5) management CLI.
//!
//! Commands:
//!   tmpfiles add <type> <path> [mode] [user] [group] [age] [arg]
//!   tmpfiles list
//!   tmpfiles rm <line-no>
//!   tmpfiles check [file|dir]
//!   tmpfiles apply <create|clean|remove>
//!   tmpfiles dir <path>
//!
//! Store: `--conf PATH`, `$SIGMAOS_TMPFILES_CONF`, else
//! `/etc/tmpfiles.d/99-sigmaos.conf`.

use std::path::PathBuf;
use std::process::ExitCode;

use systemd_tmpfiles::{
    apply, default_conf_path, parse_conf, parse_dir, TmpfilesLine, TmpfilesStore,
};

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sigmaos-systemd-tmpfiles: {msg}");
    ExitCode::FAILURE
}

const USAGE: &str = "usage: sigmaos-systemd-tmpfiles [--conf PATH] <command>\n\
         \n\
         commands:\n\
         \x20 add <type> <path> [mode] [user] [group] [age] [arg]\n\
         \x20 list\n\
         \x20 rm <line-no>\n\
         \x20 check [file|dir]\n\
         \x20 apply <create|clean|remove>\n\
         \x20 dir <path>";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}

fn help() -> ! {
    println!("{USAGE}");
    std::process::exit(0);
}

fn store_from(args: &[String]) -> Result<(TmpfilesStore, Vec<String>), ExitCode> {
    let mut path = std::env::var("SIGMAOS_TMPFILES_CONF")
        .map(PathBuf::from)
        .unwrap_or_else(|_| default_conf_path());
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--conf" {
            match it.next() {
                Some(p) => path = PathBuf::from(p),
                None => return Err(fail("--conf requires a path")),
            }
        } else {
            rest.push(a.clone());
        }
    }
    Ok((TmpfilesStore::new(path), rest))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        help();
    }
    let (store, rest) = match store_from(&args) {
        Ok(v) => v,
        Err(code) => return code,
    };
    let Some((cmd, rest)) = rest.split_first() else {
        usage();
    };
    let cmd = cmd.as_str();

    match cmd {
        "add" => {
            let Some(ty) = rest.first() else {
                return fail("usage: add <type> <path> [mode] [user] [group] [age] [arg]");
            };
            let Some(path) = rest.get(1) else {
                return fail("add needs a path");
            };
            let f = |i: usize| rest.get(i).cloned().unwrap_or_else(|| "-".into());
            let line = TmpfilesLine {
                ty: ty.clone(),
                path: path.clone(),
                mode: f(2),
                user: f(3),
                group: f(4),
                age: f(5),
                arg: f(6),
            };
            if let Err(e) = line.validate() {
                return fail(e);
            }
            match store.lines().and_then(|mut ls| {
                ls.push(line.clone());
                store.write_lines(&ls)
            }) {
                Ok(()) => {
                    println!("{}", line.to_line());
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "list" => match store.lines() {
            Ok(lines) => {
                for (i, l) in lines.iter().enumerate() {
                    println!("{:>3}  {}", i + 1, l.to_line());
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },
        "rm" => {
            let Some(n) = rest.first().and_then(|s| s.parse::<usize>().ok()) else {
                return fail("usage: rm <line-no>");
            };
            if n == 0 {
                return fail("line numbers start at 1");
            }
            match store.lines().and_then(|mut ls| {
                if n > ls.len() {
                    return Err(format!("no line {n} ({} lines)", ls.len()));
                }
                ls.remove(n - 1);
                store.write_lines(&ls)
            }) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => fail(e),
            }
        }
        "check" => {
            let target = rest
                .first()
                .map(PathBuf::from)
                .unwrap_or_else(|| store.path().to_path_buf());
            let res = if target.is_dir() {
                parse_dir(&target).map(|files| {
                    let n: usize = files.iter().map(|(_, l)| l.len()).sum();
                    (files.len(), n)
                })
            } else {
                std::fs::read_to_string(&target)
                    .map_err(|e| format!("{}: {e}", target.display()))
                    .and_then(|t| parse_conf(&t).map(|l| (1usize, l.len())))
            };
            match res {
                Ok((files, lines)) => {
                    println!(
                        "{}: {} files, {} lines, syntax ok",
                        target.display(),
                        files,
                        lines
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => fail(format!("{}: {e}", target.display())),
            }
        }
        "apply" => {
            let Some(op) = rest.first().map(String::as_str) else {
                return fail("usage: apply <create|clean|remove>");
            };
            let flag = match op {
                "create" => "--create",
                "clean" => "--clean",
                "remove" => "--remove",
                _ => return fail("apply op must be create|clean|remove"),
            };
            match apply(&store, flag) {
                Ok(()) => {
                    println!("systemd-tmpfiles {op} applied {}", store.path().display());
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "dir" => {
            let Some(d) = rest.first() else {
                return fail("usage: dir <path>");
            };
            match parse_dir(std::path::Path::new(d)) {
                Ok(files) => {
                    for (path, lines) in files {
                        println!("{}: {} lines", path.display(), lines.len());
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        _ => usage(),
    }
}
