//! CLI handlers for `tinbox search`, `tinbox login`, and `tinbox logout`.

use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::process::ExitCode;

use crate::oci::auth::{canonical_registry, remove_login, save_login, verify_registry_login};
use crate::oci::search::search_registry;

const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
const INVALID_HANDLE_VALUE: *mut c_void = (-1isize) as *mut c_void;
const ENABLE_ECHO_INPUT: u32 = 0x0004;
const SEARCH_USAGE: &str =
    "Usage: tinbox search [--registry docker.io|quay.io] [--limit N] [--json] <query>";
const LOGIN_USAGE: &str = "Usage: tinbox login [registry] [-u <user>] [--password-stdin]";

#[link(name = "kernel32")]
extern "system" {
    fn GetStdHandle(n_std_handle: u32) -> *mut c_void;
    fn GetConsoleMode(h_console_handle: *mut c_void, lp_mode: *mut u32) -> i32;
    fn SetConsoleMode(h_console_handle: *mut c_void, dw_mode: u32) -> i32;
}

struct NoEchoGuard {
    handle: *mut c_void,
    orig_mode: u32,
}

impl NoEchoGuard {
    fn enter() -> Option<Self> {
        // SAFETY: `GetStdHandle` with `STD_INPUT_HANDLE` has no safety preconditions.
        let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut orig_mode = 0u32;
        // SAFETY: `handle` is non-null/valid and `orig_mode` is a writable u32 pointer.
        if unsafe { GetConsoleMode(handle, &mut orig_mode) } == 0 {
            return None;
        }
        // SAFETY: Clearing `ENABLE_ECHO_INPUT` on the verified console input handle.
        if unsafe { SetConsoleMode(handle, orig_mode & !ENABLE_ECHO_INPUT) } == 0 {
            return None;
        }
        Some(Self { handle, orig_mode })
    }
}

impl Drop for NoEchoGuard {
    fn drop(&mut self) {
        // SAFETY: Restoring original console mode captured in `NoEchoGuard::enter`.
        unsafe { SetConsoleMode(self.handle, self.orig_mode) };
    }
}

fn take_opt<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, String> {
    *i += 1;
    args.get(*i)
        .map(String::as_str)
        .ok_or_else(|| format!("Missing value for {flag}"))
}

fn read_prompt_line(prompt: &str) -> Result<String, String> {
    eprint!("{prompt}");
    io::stderr()
        .flush()
        .map_err(|e| format!("Failed to flush prompt: {e}"))?;
    let mut line = String::new();
    io::stdin()
        .read_line(&mut line)
        .map_err(|e| format!("Failed to read input: {e}"))?;
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}

fn read_secret(password_stdin: bool) -> Result<String, String> {
    if password_stdin {
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("Failed to read password from stdin: {e}"))?;
        let trimmed = buf.trim_end_matches(['\r', '\n']).to_owned();
        if trimmed.is_empty() {
            return Err("Password/token read from stdin was empty".to_owned());
        }
        return Ok(trimmed);
    }
    let Some(_guard) = NoEchoGuard::enter() else {
        return Err("Stdin is not an interactive console; pass --password-stdin to supply a password or token.".to_owned());
    };
    let secret = read_prompt_line("Password / Token: ")?;
    eprintln!();
    if secret.is_empty() {
        return Err("Password/token cannot be empty".to_owned());
    }
    Ok(secret)
}

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("{msg}");
    ExitCode::FAILURE
}

/// CLI handler for `tinbox search [--registry docker.io|quay.io] [--limit N] [--json] <query>`.
pub fn cmd_search(args: &[String]) -> ExitCode {
    let (mut registry, mut limit, mut json_mode, mut query, mut i) =
        ("docker.io".to_owned(), 20usize, false, None::<String>, 0);
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!("{SEARCH_USAGE}");
                return ExitCode::SUCCESS;
            }
            "--json" => json_mode = true,
            "--registry" | "-r" => match take_opt(args, &mut i, "--registry") {
                Ok(v) => registry = v.to_owned(),
                Err(e) => return fail(e),
            },
            "--limit" | "-n" => match take_opt(args, &mut i, "--limit").and_then(|v| {
                v.parse::<usize>().ok().filter(|&n| n > 0).ok_or_else(|| {
                    format!("Invalid --limit value '{v}': expected a positive integer")
                })
            }) {
                Ok(n) => limit = n,
                Err(e) => return fail(e),
            },
            a if !a.starts_with('-') && query.is_none() => query = Some(a.to_owned()),
            other => return fail(format!("Unknown search argument: {other}")),
        }
        i += 1;
    }
    let Some(query) = query else {
        return fail(SEARCH_USAGE);
    };
    let hits = match search_registry(&registry, &query, limit) {
        Ok(list) => list,
        Err(err) => return fail(format!("Error searching OCI registry: {err}")),
    };
    if json_mode {
        return match serde_json::to_string_pretty(&hits) {
            Ok(s) => {
                println!("{s}");
                ExitCode::SUCCESS
            }
            Err(err) => fail(format!("JSON serialization error: {err}")),
        };
    }
    if hits.is_empty() {
        println!("No repositories found on {registry} matching '{query}'.");
        return ExitCode::SUCCESS;
    }
    println!(
        "{:<36} {:>7} {:>8}  DESCRIPTION",
        "NAME", "STARS", "OFFICIAL"
    );
    for hit in &hits {
        let official = if hit.is_official { "yes" } else { "" };
        let desc: String = hit
            .description
            .replace(['\r', '\n'], " ")
            .chars()
            .take(60)
            .collect();
        println!(
            "{:<36} {:>7} {:>8}  {}",
            hit.name, hit.star_count, official, desc
        );
    }
    ExitCode::SUCCESS
}

/// CLI handler for `tinbox login [registry] [-u <user>] [--password-stdin]`.
pub fn cmd_login(args: &[String]) -> ExitCode {
    let (mut registry, mut registry_set, mut username, mut password_stdin, mut i) =
        ("docker.io".to_owned(), false, None::<String>, false, 0);
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!("{LOGIN_USAGE}");
                return ExitCode::SUCCESS;
            }
            "--password-stdin" => password_stdin = true,
            "-u" | "--username" => match take_opt(args, &mut i, "-u / --username") {
                Ok(v) => username = Some(v.to_owned()),
                Err(e) => return fail(e),
            },
            a if !a.starts_with('-') && !registry_set => {
                registry = a.to_owned();
                registry_set = true;
            }
            other => return fail(format!("Unknown login argument: {other}")),
        }
        i += 1;
    }
    let user = match username {
        Some(u) => u,
        None => match read_prompt_line("Username: ") {
            Ok(u) if !u.trim().is_empty() => u.trim().to_owned(),
            Ok(_) => return fail("Username cannot be empty"),
            Err(err) => return fail(format!("Error reading username: {err}")),
        },
    };
    let secret = match read_secret(password_stdin) {
        Ok(s) => s,
        Err(err) => return fail(format!("Error: {err}")),
    };
    let canonical = canonical_registry(&registry);
    if let Err(err) = verify_registry_login(&canonical, &user, &secret) {
        return fail(err);
    }
    match save_login(&canonical, &user, &secret) {
        Ok(path) => {
            println!(
                "Login Succeeded for {canonical} (stored in {})",
                path.display()
            );
            ExitCode::SUCCESS
        }
        Err(err) => fail(format!("Failed to save credentials: {err}")),
    }
}

/// CLI handler for `tinbox logout [registry]`.
pub fn cmd_logout(args: &[String]) -> ExitCode {
    let mut registry: Option<String> = None;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("Usage: tinbox logout [registry]");
                return ExitCode::SUCCESS;
            }
            a if !a.starts_with('-') && registry.is_none() => registry = Some(a.to_owned()),
            other => return fail(format!("Unknown logout argument: {other}")),
        }
    }
    let canonical = canonical_registry(registry.as_deref().unwrap_or("docker.io"));
    match remove_login(&canonical) {
        Ok(true) => {
            println!("Removed login credentials for {canonical}.");
            ExitCode::SUCCESS
        }
        Ok(false) => {
            println!("No stored Tinbox credentials found for {canonical}.");
            ExitCode::SUCCESS
        }
        Err(err) => fail(format!("Failed to remove credentials: {err}")),
    }
}
