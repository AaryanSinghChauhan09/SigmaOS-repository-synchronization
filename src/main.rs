#![forbid(unsafe_code)]
//! SigmaOS-repository-synchronization — repo mirror sync CLI.
//!
//! Commands:
//!   list                      — configured mirrors
//!   add <name> <src> <dst> [opts]  — opts: comma list (delete,compress,...)
//!   remove <name>
//!   sync <name> [--dry-run]   — run rsync for the mirror
//!   check <name>              — dry-run with itemized changes
//!   path                      — show config file location

use std::process::ExitCode;

use repository_synchronization::{
    config_path, load_mirrors, remove_mirror, sync, upsert_mirror, Mirror,
};

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sigmaos-repo-sync: {msg}");
    ExitCode::FAILURE
}

const USAGE: &str = "usage: sigmaos-repo-sync <command>\n\
         \n\
         commands:\n\
         \x20 list\n\
         \x20 add <name> <source> <dest> [opt,opt,...]\n\
         \x20   opts: delete compress perms links update checksum verbose\n\
         \x20        exclude:PATTERN include:PATTERN\n\
         \x20 remove <name>\n\
         \x20 sync <name> [--dry-run]\n\
         \x20 check <name>\n\
         \x20 path";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}

fn help() -> ! {
    println!("{USAGE}");
    std::process::exit(0);
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        help();
    }
    let Some((cmd, rest)) = args.split_first() else {
        usage();
    };
    match cmd.as_str() {
        "path" => {
            println!("{}", config_path().display());
            ExitCode::SUCCESS
        }
        "list" => match load_mirrors() {
            Ok(ms) => {
                if ms.is_empty() {
                    println!("no mirrors configured ({})", config_path().display());
                }
                for m in &ms {
                    println!(
                        "{:<16} {} -> {}  [{}]",
                        m.name,
                        m.source,
                        m.dest,
                        m.opts.join(",")
                    );
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },
        "add" => {
            let (Some(name), Some(src), Some(dst)) = (rest.first(), rest.get(1), rest.get(2))
            else {
                return fail("usage: add <name> <source> <dest> [opts]");
            };
            let opts = rest
                .get(3)
                .map(|s| {
                    s.split(',')
                        .map(|x| x.trim().to_string())
                        .filter(|x| !x.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let m = Mirror {
                name: name.clone(),
                source: src.clone(),
                dest: dst.clone(),
                opts,
            };
            match upsert_mirror(m) {
                Ok(()) => {
                    println!("mirror {name}: {src} -> {dst}");
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "remove" => {
            let Some(name) = rest.first() else {
                return fail("usage: remove <name>");
            };
            match remove_mirror(name) {
                Ok(true) => {
                    println!("removed mirror {name}");
                    ExitCode::SUCCESS
                }
                Ok(false) => fail(format!("no such mirror: {name}")),
                Err(e) => fail(e),
            }
        }
        "sync" | "check" => {
            let Some(name) = rest.first() else {
                return fail(format!("usage: {} <name>", cmd));
            };
            let dry = cmd == "check" || rest.iter().any(|a| a == "--dry-run");
            let mirrors = match load_mirrors() {
                Ok(m) => m,
                Err(e) => return fail(e),
            };
            let Some(m) = mirrors.iter().find(|m| &m.name == name) else {
                return fail(format!("no such mirror: {name}"));
            };
            match sync(m, dry) {
                Ok(out) => {
                    print!("{out}");
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        _ => usage(),
    }
}
