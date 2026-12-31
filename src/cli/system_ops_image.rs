//! CLI handlers for `tinbox tag`, `tinbox save`, and `tinbox load`.

use std::path::PathBuf;
use std::process::ExitCode;

use tinbox::oci::store::ImageStore;

use crate::cli::spec_parse::print_json;

/// CLI handler for `tinbox tag <src> <dst> [--json]`.
pub(crate) fn cmd_tag(args: &[String]) -> ExitCode {
    let mut json_mode = false;
    let mut positionals = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--json" => json_mode = true,
            "-h" | "--help" => {
                println!("Usage: tinbox tag <src> <dst> [--json]");
                return ExitCode::SUCCESS;
            }
            a if !a.starts_with('-') => positionals.push(a.to_owned()),
            other => {
                eprintln!("Unknown tag argument: {other}");
                return ExitCode::FAILURE;
            }
        }
    }
    if positionals.len() != 2 {
        eprintln!("Usage: tinbox tag <src> <dst> [--json]");
        return ExitCode::FAILURE;
    }
    let store = ImageStore::new(ImageStore::default_engine_root().join(".cache"));
    let rec = match store.tag_image(&positionals[0], &positionals[1]) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("Error tagging image: {err}");
            return ExitCode::FAILURE;
        }
    };
    if json_mode {
        return print_json(&rec);
    }
    println!("Tagged {} -> {}", positionals[0], rec.reference);
    ExitCode::SUCCESS
}

/// CLI handler for `tinbox save -o <file.tar> <image> [--json]`.
pub(crate) fn cmd_save(args: &[String]) -> ExitCode {
    let mut out_path: Option<PathBuf> = None;
    let mut image: Option<String> = None;
    let mut json_mode = false;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => json_mode = true,
            "-h" | "--help" => {
                println!("Usage: tinbox save -o <file.tar> <image> [--json]");
                return ExitCode::SUCCESS;
            }
            "-o" | "--output" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Missing value for -o <file.tar>");
                    return ExitCode::FAILURE;
                };
                out_path = Some(PathBuf::from(v));
                i += 1;
            }
            a if !a.starts_with('-') && image.is_none() => image = Some(a.to_owned()),
            other => {
                eprintln!("Unknown save argument: {other}");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }
    let (Some(out_path), Some(image)) = (out_path, image) else {
        eprintln!("Usage: tinbox save -o <file.tar> <image> [--json]");
        return ExitCode::FAILURE;
    };
    let store = ImageStore::new(ImageStore::default_engine_root().join(".cache"));
    let rec = match store.save_image_tar(&image, &out_path) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("Error saving image '{image}': {err}");
            return ExitCode::FAILURE;
        }
    };
    if json_mode {
        return print_json(&serde_json::json!({
            "image": rec.reference,
            "output": out_path.to_string_lossy(),
            "erofs_size_bytes": rec.erofs_size_bytes,
            "erofs_sha256": rec.erofs_sha256,
        }));
    }
    println!("Saved {} -> {}", rec.reference, out_path.display());
    ExitCode::SUCCESS
}

/// CLI handler for `tinbox load -i <file.tar> [--json]`.
pub(crate) fn cmd_load(args: &[String]) -> ExitCode {
    let mut in_path: Option<PathBuf> = None;
    let mut json_mode = false;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => json_mode = true,
            "-h" | "--help" => {
                println!("Usage: tinbox load -i <file.tar> [--json]");
                return ExitCode::SUCCESS;
            }
            "-i" | "--input" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Missing value for -i <file.tar>");
                    return ExitCode::FAILURE;
                };
                in_path = Some(PathBuf::from(v));
                i += 1;
            }
            other => {
                eprintln!("Unknown load argument: {other}");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }
    let Some(in_path) = in_path else {
        eprintln!("Usage: tinbox load -i <file.tar> [--json]");
        return ExitCode::FAILURE;
    };
    let store = ImageStore::new(ImageStore::default_engine_root().join(".cache"));
    let rec = match store.load_image_tar(&in_path) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("Error loading image '{}': {err}", in_path.display());
            return ExitCode::FAILURE;
        }
    };
    if json_mode {
        return print_json(&rec);
    }
    println!("Loaded image: {}", rec.reference);
    ExitCode::SUCCESS
}
