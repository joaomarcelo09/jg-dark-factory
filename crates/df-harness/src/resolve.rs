//! Finding each harness's native binary the same way from a shell and from a desktop launcher.
//!
//! Order: the adapter's known native install locations under the user's home, then `PATH`.
//! Every candidate is followed through symlinks and must be an ELF executable. A `#!` script is
//! never run: if it is a known wrapper (Codex's Node launcher) the native binary it starts is
//! found instead; otherwise it is refused with a clear error.

use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::Harness;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResolveError {
    #[error("{binary} not found (looked in {looked}); install it, or check that it is on PATH")]
    NotFound { binary: String, looked: String },
    #[error(
        "{path} is a #! wrapper script, not the native {binary} install; install the native binary or point PATH at it"
    )]
    Wrapper { binary: String, path: PathBuf },
    #[error("{path} is not an executable ELF binary")]
    NotExecutable { path: PathBuf },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Elf,
    Script,
    Other,
}

pub fn file_kind(path: &Path) -> FileKind {
    let mut buf = [0u8; 4];
    let Ok(mut f) = fs::File::open(path) else {
        return FileKind::Other;
    };
    match f.read(&mut buf) {
        Ok(n) if n >= 4 && buf == [0x7f, b'E', b'L', b'F'] => FileKind::Elf,
        Ok(n) if n >= 2 && &buf[..2] == b"#!" => FileKind::Script,
        _ => FileKind::Other,
    }
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// For a known wrapper script, the native binary it launches.
fn native_behind_wrapper(binary: &str, script: &Path) -> Option<PathBuf> {
    if binary != "codex" {
        return None;
    }
    // npm layout: <prefix>/bin/codex -> <prefix>/lib/node_modules/@openai/codex/bin/codex.js
    let real = fs::canonicalize(script).ok()?;
    let mut dirs: Vec<PathBuf> = Vec::new();
    for anc in real.ancestors() {
        if anc.join("package.json").exists() && anc.ends_with("codex") {
            dirs.push(anc.to_path_buf());
        }
        let candidate = anc.join("lib/node_modules/@openai/codex");
        if candidate.is_dir() {
            dirs.push(candidate);
        }
    }
    let triple = match std::env::consts::ARCH {
        "x86_64" => "x86_64-unknown-linux-musl",
        "aarch64" => "aarch64-unknown-linux-musl",
        _ => return None,
    };
    let pkg = match std::env::consts::ARCH {
        "x86_64" => "codex-linux-x64",
        _ => "codex-linux-arm64",
    };
    dirs.into_iter().find_map(|d| {
        [
            d.join(format!(
                "node_modules/@openai/{pkg}/vendor/{triple}/codex/codex"
            )),
            d.join(format!("vendor/{triple}/codex/codex")),
        ]
        .into_iter()
        .find(|p| is_executable(p) && file_kind(p) == FileKind::Elf)
    })
}

fn check(binary: &str, path: &Path) -> Result<PathBuf, ResolveError> {
    let real = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !is_executable(&real) {
        return Err(ResolveError::NotExecutable {
            path: path.to_path_buf(),
        });
    }
    match file_kind(&real) {
        FileKind::Elf => Ok(real),
        FileKind::Script => native_behind_wrapper(binary, path).ok_or(ResolveError::Wrapper {
            binary: binary.to_string(),
            path: path.to_path_buf(),
        }),
        FileKind::Other => Err(ResolveError::NotExecutable {
            path: path.to_path_buf(),
        }),
    }
}

/// Resolves the native binary of `harness`, given the user's home and a `PATH` value.
pub fn resolve_binary(
    harness: &dyn Harness,
    user_home: &Path,
    path_var: &str,
) -> Result<PathBuf, ResolveError> {
    let binary = harness.binary_name();
    let mut looked = Vec::new();
    let mut first_error = None;
    let candidates = harness
        .native_candidates(user_home)
        .into_iter()
        .chain(std::env::split_paths(path_var).map(|d| d.join(binary)));
    for candidate in candidates {
        looked.push(candidate.display().to_string());
        if !candidate.exists() {
            continue;
        }
        match check(binary, &candidate) {
            Ok(p) => return Ok(p),
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
    Err(first_error.unwrap_or(ResolveError::NotFound {
        binary: binary.to_string(),
        looked: looked.join(", "),
    }))
}
