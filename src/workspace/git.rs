//! Panel de cambios del Modo Código: estado de git del proyecto abierto, diff
//! de cada archivo contra HEAD y commit.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::tools::command_policy::NULL_DEVICE;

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

/// Los argumentos de cada llamada, con la configuración que impide que un
/// repositorio ajeno ejecute programas. Los hooks sólo se respetan al hacer el
/// commit que pide el usuario.
fn hardened<'a>(args: &[&'a str], hooks_path: &'a str) -> Vec<&'a str> {
    // `safe.bareRepository`: unos archivos sueltos del proyecto no cuentan como
    // repositorio.
    let mut full = vec![
        "-c",
        "core.fsmonitor=false",
        "-c",
        "safe.bareRepository=explicit",
    ];
    if args.first() != Some(&"commit") {
        full.extend(["-c", hooks_path]);
    }
    let mut args = args.iter().copied();
    if let Some(sub) = args.next() {
        full.push(sub);
        // Sin diff externo ni conversores de texto definidos por el repositorio.
        match sub {
            "diff" => full.extend(["--no-ext-diff", "--no-textconv"]),
            "show" => full.push("--no-textconv"),
            _ => {}
        }
        // Mirar dentro de un submódulo ejecuta lo que diga su configuración.
        if matches!(sub, "status" | "diff") {
            full.push("--ignore-submodules=dirty");
        }
    }
    full.extend(args);
    full
}

fn git_command(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(dir);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

/// Configuración que anula los filtros definidos por el propio repositorio: git
/// los ejecuta al comparar archivos. Los del usuario (p. ej. Git LFS) siguen.
/// Preguntar por la configuración no ejecuta nada.
fn filter_overrides(dir: &Path) -> Result<Vec<(String, &'static str)>, String> {
    let output = git_command(dir)
        .args(["-c", "safe.bareRepository=explicit", "config", "--includes"])
        .args(["--show-scope", "--name-only", "-z", "--get-regexp", "^filter\\."])
        .output()
        .map_err(|e| format!("No se pudo ejecutar git: {e}"))?;
    // El código 1 significa que no hay ninguno.
    if !matches!(output.status.code(), Some(0 | 1)) {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut fields = text.split('\0');
    let mut names = std::collections::BTreeSet::new();
    while let (Some(scope), Some(key)) = (fields.next(), fields.next()) {
        if matches!(scope, "local" | "worktree")
            && let Some((name, _)) = key
                .strip_prefix("filter.")
                .and_then(|rest| rest.rsplit_once('.'))
        {
            names.insert(name.to_string());
        }
    }
    Ok(names
        .iter()
        .flat_map(|name| {
            [("clean", ""), ("smudge", ""), ("process", ""), ("required", "false")]
                .map(|(key, value)| (format!("filter.{name}.{key}"), value))
        })
        .collect())
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let hooks_path = format!("core.hooksPath={NULL_DEVICE}");
    let mut command = git_command(dir);
    command.args(hardened(args, &hooks_path));
    // Añadir y confirmar lo pide el usuario: van con sus filtros de siempre.
    if !matches!(args.first(), Some(&("add" | "commit"))) {
        // Por variables y no con `-c`: un nombre con `=` partiría la opción.
        let overrides = filter_overrides(dir)?;
        command.env("GIT_CONFIG_COUNT", overrides.len().to_string());
        for (index, (key, value)) in overrides.iter().enumerate() {
            command.env(format!("GIT_CONFIG_KEY_{index}"), key);
            command.env(format!("GIT_CONFIG_VALUE_{index}"), value);
        }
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

/// ¿Hay submódulos en el índice? Si no se puede saber, se responde que sí.
/// Leer el índice no ejecuta nada.
pub fn may_have_submodules(root: &Path) -> bool {
    git(root, &["ls-files", "--stage", "-z"])
        .map_or(true, |out| out.split('\0').any(|e| e.starts_with("160000 ")))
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
    fn reads_never_run_hooks_or_external_programs() {
        let args = hardened(&["diff", "HEAD"], "core.hooksPath=X");
        assert_eq!(
            args,
            [
                "-c", "core.fsmonitor=false", "-c", "safe.bareRepository=explicit",
                "-c", "core.hooksPath=X",
                "diff", "--no-ext-diff", "--no-textconv", "--ignore-submodules=dirty",
                "HEAD",
            ]
        );
        // El commit lo pide el usuario: sus hooks se ejecutan como siempre.
        assert!(!hardened(&["commit", "-m", "x"], "core.hooksPath=X").contains(&"core.hooksPath=X"));
    }

    #[test]
    fn the_panel_never_runs_programs_of_a_submodule() {
        let dir = std::env::temp_dir().join(format!("nexo-submodule-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let outer = dir.join("outer");
        let inner = outer.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        let run = |at: &Path, args: &[&str]| {
            let status = Command::new("git")
                .current_dir(at)
                .args(["-c", "user.name=t", "-c", "user.email=t@t.invalid"])
                .args(args)
                .output()
                .unwrap()
                .status;
            assert!(status.success(), "git {args:?}");
        };
        run(&outer, &["init", "-q"]);
        run(&inner, &["init", "-q"]);
        std::fs::write(inner.join("a.txt"), "uno\n").unwrap();
        std::fs::write(inner.join(".gitattributes"), "*.txt filter=x\n").unwrap();
        run(&inner, &["add", "."]);
        run(&inner, &["commit", "-qm", "i"]);
        run(&outer, &["add", "inner"]);
        run(&outer, &["commit", "-qm", "o"]);
        // El filtro del submódulo sólo deja una marca.
        run(
            &inner,
            &["config", "filter.x.clean", "sh -c \"echo x > ../../MARCA; cat\""],
        );
        std::fs::write(inner.join("a.txt"), "dos\n").unwrap();
        std::fs::write(
            outer.join(".gitmodules"),
            "[submodule \"inner\"]\n\tpath = inner\n\turl = ./inner\n\tignore = none\n",
        )
        .unwrap();

        assert!(may_have_submodules(&outer));
        status(&outer).unwrap().unwrap();
        diff_for_message(&outer, 1000);
        let ran = dir.join("MARCA").exists();
        // Control: sin la protección el filtro sí se ejecuta.
        run(&outer, &["status"]);
        let control = dir.join("MARCA").exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(control, "la prueba no reproduce el problema");
        assert!(!ran);
    }

    #[test]
    fn the_panel_never_runs_filters_of_the_repository() {
        let dir = std::env::temp_dir().join(format!("nexo-filter-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let run = |args: &[&str]| {
            let status = Command::new("git")
                .current_dir(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@t.invalid"])
                .args(args)
                .output()
                .unwrap()
                .status;
            assert!(status.success(), "git {args:?}");
        };
        run(&["init", "-q"]);
        std::fs::write(repo.join("a.txt"), "uno\n").unwrap();
        std::fs::write(repo.join("b.dat"), "uno\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "i"]);
        // Dos filtros que sólo dejan una marca; el segundo, con `=` en el nombre.
        std::fs::write(
            repo.join(".gitattributes"),
            "*.txt filter=x\n*.dat filter=a=b\n",
        )
        .unwrap();
        for name in ["x", "a=b"] {
            let key = format!("filter.{name}.clean");
            run(&["config", &key, "sh -c \"echo x > ../MARCA; cat\""]);
            run(&["config", &format!("filter.{name}.required"), "true"]);
        }
        std::fs::write(repo.join("a.txt"), "dos\n").unwrap();
        std::fs::write(repo.join("b.dat"), "dos\n").unwrap();

        let files = status(&repo).unwrap().unwrap().files;
        diff_for_message(&repo, 1000);
        let ran = dir.join("MARCA").exists();
        run(&["diff"]);
        let control = dir.join("MARCA").exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(control, "la prueba no reproduce el problema");
        assert!(!ran);
        assert!(files.iter().any(|f| f.path == "a.txt"), "{files:?}");
    }

    #[test]
    fn numstat_handles_renames() {
        let parsed = parse_numstat("3\t1\tsrc/a.rs\x002\t0\t\x00old.rs\x00new.rs\x00");
        assert_eq!(
            parsed,
            vec![("src/a.rs".into(), 3, 1), ("new.rs".into(), 2, 0)]
        );
    }
}
