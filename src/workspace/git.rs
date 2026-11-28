//! Panel de cambios del Modo Código: estado de git del proyecto abierto, diff
//! de cada archivo contra HEAD y commit.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Archivo con cambios según `git status`.
#[derive(Debug, Clone)]
pub struct GitFile {
    /// Ruta relativa a la raíz del repositorio, con `/`.
    pub path: String,
    /// Código XY de `git status --porcelain` (p. ej. " M", "??", "A ").
    pub code: String,
    pub added: usize,
    pub removed: usize,
}

impl GitFile {
    pub fn is_untracked(&self) -> bool {
        self.code == "??"
    }

    pub fn is_deleted(&self) -> bool {
        self.code.contains('D')
    }

    /// Letra que se muestra en la lista (M, A, D, R, U).
    pub fn letter(&self) -> char {
        if self.is_untracked() {
            return 'U';
        }
        self.code
            .chars()
            .find(|c| *c != ' ')
            .unwrap_or('M')
    }
}

#[derive(Debug, Clone)]
pub struct GitStatus {
    pub top: PathBuf,
    pub branch: String,
    pub files: Vec<GitFile>,
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new("git");
    command.current_dir(dir).args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let output = command
        .output()
        .map_err(|e| format!("No se pudo ejecutar git: {e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        Err(if stderr.is_empty() { stdout } else { stderr })
    }
}

/// Estado del repositorio que contiene `root` (`Ok(None)` si no es un repo).
pub fn status(root: &Path) -> Result<Option<GitStatus>, String> {
    let Ok(top) = git(root, &["rev-parse", "--show-toplevel"]) else {
        return Ok(None);
    };
    let top = PathBuf::from(top.trim());
    let branch = git(&top, &["rev-parse", "--abbrev-ref", "HEAD"])
        .map(|b| b.trim().to_string())
        .unwrap_or_else(|_| "(sin commits)".into());
    let porcelain = git(&top, &["status", "--porcelain=v1", "-uall", "-z"])?;
    let numstat = git(&top, &["diff", "HEAD", "--numstat", "-z"]).unwrap_or_default();
    let stats = parse_numstat(&numstat);

    let mut files = Vec::new();
    let mut entries = porcelain.split('\0').filter(|e| !e.is_empty());
    while let Some(entry) = entries.next() {
        if entry.len() < 4 {
            continue;
        }
        let code = entry[..2].to_string();
        let path = entry[3..].to_string();
        // En renombrados, la ruta de origen viene en la entrada siguiente.
        if code.starts_with('R') || code.starts_with('C') {
            entries.next();
        }
        let (added, removed) = match stats.iter().find(|(p, _, _)| *p == path) {
            Some((_, a, r)) => (*a, *r),
            None if code == "??" => (
                std::fs::read(top.join(&path))
                    .map(|b| String::from_utf8_lossy(&b).lines().count())
                    .unwrap_or(0),
                0,
            ),
            None => (0, 0),
        };
        files.push(GitFile {
            path,
            code,
            added,
            removed,
        });
    }
    Ok(Some(GitStatus { top, branch, files }))
}

/// `git diff --numstat -z`: «añadidas\teliminadas\truta\0».
fn parse_numstat(text: &str) -> Vec<(String, usize, usize)> {
    let mut out = Vec::new();
    let mut parts = text.split('\0').filter(|p| !p.is_empty());
    while let Some(part) = parts.next() {
        let mut fields = part.splitn(3, '\t');
        let added = fields.next().and_then(|a| a.parse().ok()).unwrap_or(0);
        let removed = fields.next().and_then(|r| r.parse().ok()).unwrap_or(0);
        let path = match fields.next() {
            // Renombrado: la ruta está vacía y siguen origen y destino.
            Some("") => {
                parts.next();
                parts.next().unwrap_or_default().to_string()
            }
            Some(path) => path.to_string(),
            None => continue,
        };
        out.push((path, added, removed));
    }
    out
}

/// Contenido en HEAD y en disco de un archivo del repositorio.
pub fn versions(top: &Path, path: &str) -> (String, String) {
    let old = git(top, &["show", &format!("HEAD:{path}")]).unwrap_or_default();
    let new = std::fs::read(top.join(path))
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    (old, new)
}

/// `git add -A` y `git commit -m <mensaje>`. Devuelve la línea de resumen.
pub fn commit_all(top: &Path, message: &str) -> Result<String, String> {
    if message.trim().is_empty() {
        return Err("Escribe un mensaje para el commit".into());
    }
    git(top, &["add", "-A"])?;
    let out = git(top, &["commit", "-m", message.trim()])?;
    Ok(out.lines().next().unwrap_or("Commit creado").to_string())
}

/// Resumen de los cambios para pedir un mensaje de commit al modelo.
pub fn diff_for_message(top: &Path, max_chars: usize) -> String {
    let stat = git(top, &["diff", "HEAD", "--stat"]).unwrap_or_default();
    let untracked = git(top, &["ls-files", "--others", "--exclude-standard"]).unwrap_or_default();
    let diff = git(top, &["diff", "HEAD"]).unwrap_or_default();
    let mut text = format!("{stat}\nArchivos nuevos:\n{untracked}\n\n{diff}");
    if text.chars().count() > max_chars {
        text = text.chars().take(max_chars).collect();
        text.push_str("\n[… diff truncado …]");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numstat_handles_renames() {
        let parsed = parse_numstat("3\t1\tsrc/a.rs\x002\t0\t\x00old.rs\x00new.rs\x00");
        assert_eq!(
            parsed,
            vec![("src/a.rs".into(), 3, 1), ("new.rs".into(), 2, 0)]
        );
    }
}
