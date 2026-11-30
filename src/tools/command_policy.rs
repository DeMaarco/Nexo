//! Qué puede hacer el agente sin preguntar: qué comandos son de sólo lectura y
//! qué reglas «Permitir siempre» se guardan.
//!
//! La lista es diminuta a propósito. PowerShell y cada programa vuelven a
//! interpretar lo escrito (comillas, comodines, listas, archivos de
//! configuración), así que validar rutas y opciones sueltas no es seguro. Para
//! leer y buscar, el agente tiene sus propias herramientas, limitadas por
//! `FsGuard`.

use std::path::Path;

/// Listados y carpeta actual, siempre sin argumentos.
const LISTINGS: [&str; 6] = ["ls", "dir", "gci", "get-childitem", "pwd", "get-location"];

/// Opciones admitidas en cada consulta de git. Ninguna recibe rutas ni texto
/// libre: con rutas, `git diff` puede leer archivos de fuera del repositorio.
fn git_options(sub: &str) -> Option<&'static [&'static str]> {
    Some(match sub {
        "status" => &["-s", "--short", "-b", "--branch", "--porcelain"],
        "diff" => &[
            "--stat",
            "--shortstat",
            "--numstat",
            "--cached",
            "--staged",
            "--name-only",
            "--name-status",
        ],
        "log" => &[
            "-p",
            "--oneline",
            "--stat",
            "--graph",
            "--all",
            "--decorate",
            "--name-only",
            "--name-status",
        ],
        "show" => &["--oneline", "--stat", "--name-only", "--name-status"],
        // Sin nombres: uno suelto crearía una rama.
        "branch" => &[
            "-a",
            "-r",
            "-v",
            "-vv",
            "--all",
            "--remotes",
            "--verbose",
            "--show-current",
        ],
        "ls-files" => &["-m", "--modified", "--others", "--exclude-standard"],
        _ => return None,
    })
}

fn git_query(sub: &str, options: &[&str]) -> bool {
    let Some(allowed) = git_options(sub) else {
        return false;
    };
    let number = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_digit());
    let mut options = options.iter();
    while let Some(option) = options.next() {
        let limit = sub == "log"
            && (option.strip_prefix('-').is_some_and(number)
                || (*option == "-n" && options.next().is_some_and(|n| number(n))));
        if !limit && !allowed.contains(option) {
            return false;
        }
    }
    true
}

/// ¿El comando sólo consulta? Es lo único que se ejecuta sin preguntar en
/// Supervisado y en Plan. Compilar y probar ejecutan código del proyecto, así
/// que no cuentan.
pub fn is_read_only(command: &str, root: &Path) -> bool {
    // Sin comillas, rutas, comodines, variables ni separadores no queda nada
    // que PowerShell pueda interpretar de otra manera.
    if !command
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '-')
    {
        return false;
    }
    let words: Vec<&str> = command.split(' ').filter(|w| !w.is_empty()).collect();
    match words.as_slice() {
        [name] => LISTINGS.contains(&name.to_ascii_lowercase().as_str()),
        ["node" | "python" | "py", "--version"] => true,
        ["git", sub, options @ ..] => git_query(sub, options) && is_plain_repository(root),
        _ => false,
    }
}

// ------------------------------------------------------------------ reglas

/// Regla «Permitir siempre» de un comando: el comando exacto, tal como se vio.
/// No se ofrece para varios comandos juntos ni para partes que cambian solas.
pub fn command_rule(command: &str) -> Option<String> {
    let command = command.trim();
    let compound = command.contains([';', '|', '&', '`', '$', '(', ')', '{', '}', '<', '>', '@'])
        || command.chars().any(|c| {
            c.is_control()
                || (c.is_whitespace() && !c.is_ascii())
                || matches!(c, '\u{2013}'..='\u{2015}' | '\u{2018}'..='\u{201f}')
        });
    // `web_fetch` tiene sus propias reglas, por sitio.
    let download = command
        .split_whitespace()
        .next()
        .is_some_and(|w| w.eq_ignore_ascii_case("web_fetch"));
    (!command.is_empty() && !compound && !download).then(|| command.to_string())
}

/// Regla de descarga: el sitio (esquema, dominio y puerto), no cada página.
pub fn web_rule(url: &reqwest::Url) -> String {
    format!("web_fetch {}", url.origin().ascii_serialization())
}

/// ¿Hay una regla guardada para este comando exacto?
pub fn is_allowed(rules: &[String], command: &str) -> bool {
    command_rule(command).is_some_and(|rule| rules.contains(&rule))
}

// ------------------------------------------------------------------ git

pub const NULL_DEVICE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// Variables que impiden que un repositorio haga ejecutar programas a git en los
/// comandos que se lanzan sin preguntar.
pub fn safe_git_env() -> [(&'static str, &'static str); 7] {
    [
        ("GIT_CONFIG_COUNT", "3"),
        ("GIT_CONFIG_KEY_0", "core.fsmonitor"),
        ("GIT_CONFIG_VALUE_0", "false"),
        ("GIT_CONFIG_KEY_1", "core.hooksPath"),
        ("GIT_CONFIG_VALUE_1", NULL_DEVICE),
        ("GIT_CONFIG_KEY_2", "safe.bareRepository"),
        ("GIT_CONFIG_VALUE_2", "explicit"),
    ]
}

/// ¿La raíz tiene un repositorio corriente y sin submódulos, que no puede hacer
/// que git ejecute programas ni mire fuera? El agente no puede escribir en `.git`.
/// Ante cualquier cosa rara (`.git` que es un archivo o un enlace, submódulos,
/// claves poco comunes) hasta `git status` se pregunta.
pub fn is_plain_repository(root: &Path) -> bool {
    let git = root.join(".git");
    git.symlink_metadata().is_ok_and(|m| m.is_dir())
        // `alternates` hace que git lea objetos de otra ruta, incluso de red.
        && ["commondir", "config.worktree", "modules", "objects/info/alternates"]
            .iter()
            .all(|name| !git.join(name).exists())
        && std::fs::read_to_string(git.join("config")).is_ok_and(|text| config_is_plain(&text))
        // En los submódulos git usa la configuración de cada uno, que puede
        // ejecutar programas al hacer `status` o `diff`.
        && !crate::workspace::git::may_have_submodules(root)
}

/// Claves inofensivas de cada sección de la configuración local.
fn plain_keys(section: &str) -> Option<&'static [&'static str]> {
    Some(match section {
        "core" => &[
            "repositoryformatversion",
            "filemode",
            "bare",
            "logallrefupdates",
            "symlinks",
            "ignorecase",
            "precomposeunicode",
            "protectntfs",
            "autocrlf",
            "safecrlf",
            "eol",
            "longpaths",
            "fscache",
            "hidedotfiles",
            "quotepath",
        ],
        "remote" => &["url", "pushurl", "fetch", "gh-resolved"],
        "branch" => &["remote", "merge", "rebase", "vscode-merge-base"],
        "user" => &["name", "email"],
        // Las dejan Git LFS y `git clone --recurse-submodules`.
        "lfs" => &["repositoryformatversion"],
        "submodule" => &["active"],
        _ => return None,
    })
}

/// Sólo pasa lo que se entiende línea a línea: git admite formas retorcidas
/// (`[a] clave = x`, `[a][b]`) que no se intentan interpretar.
fn config_is_plain(config: &str) -> bool {
    let mut keys: Option<&[&str]> = None;
    config.lines().all(|line| {
        let line = line.trim_matches([' ', '\t']);
        if line.is_empty() || line.starts_with(['#', ';']) {
            return true;
        }
        if let Some(header) = line.strip_prefix('[') {
            let Some(header) = header.strip_suffix(']') else {
                return false;
            };
            let (name, subsection) = match header.split_once(' ') {
                Some((name, rest)) => (name, Some(rest)),
                None => (header, None),
            };
            if let Some(subsection) = subsection {
                let inner = subsection
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'));
                if inner.is_none_or(|s| s.contains(['"', '\\', '[', ']'])) {
                    return false;
                }
            }
            keys = plain_keys(&name.to_ascii_lowercase());
            return keys.is_some();
        }
        let (key, value) = line.split_once('=').unwrap_or((line, ""));
        let key = key.trim_end_matches([' ', '\t']).to_ascii_lowercase();
        // Una `\` final continúa el valor en la línea siguiente.
        keys.is_some_and(|keys| keys.contains(&key.as_str())) && !value.ends_with('\\')
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const PLAIN_CONFIG: &str = "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\
        [remote \"origin\"]\n\turl = https://example.invalid/a.git\n\
        \tfetch = +refs/heads/*:refs/remotes/origin/*\n\
        [branch \"main\"]\n\tremote = origin\n\tmerge = refs/heads/main\n\
        [lfs]\n\trepositoryformatversion = 0\n[submodule]\n\tactive = .\n";

    fn run_git(dir: &std::path::Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    /// Carpeta de prueba con un repositorio git corriente.
    struct Project(PathBuf);

    impl Project {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("nexo-policy-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            run_git(&dir, &["init", "-q"]);
            std::fs::write(dir.join(".git/config"), PLAIN_CONFIG).unwrap();
            Self(dir)
        }
    }

    impl Drop for Project {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn only_simple_queries_run_without_asking() {
        let project = Project::new("safe");
        for command in [
            "git status",
            "git status --short -b",
            "git diff",
            "git diff --staged --stat",
            "git log -5 --oneline",
            "git log -n 3 -p",
            "git show --stat",
            "git branch -a",
            "git ls-files",
            "ls",
            "Get-ChildItem",
            "pwd",
            "node --version",
            "python --version",
        ] {
            assert!(is_read_only(command, &project.0), "{command}");
        }
    }

    #[test]
    fn everything_else_asks() {
        let project = Project::new("ask");
        for command in [
            "",
            // Comandos escondidos.
            "echo (Remove-Item -Recurse -Force src)",
            "echo --%,a '|Remove-Item -Recurse -Force src #'",
            "ls\rRemove-Item x",
            "ls\nRemove-Item x",
            "git status; Remove-Item x",
            "git status && Remove-Item x",
            "git status | Remove-Item",
            "ls \u{2013}Recurse",
            "ls\u{a0}x",
            // Programas, opciones y rutas.
            "rg main",
            "rg x \"a\",--pre=calc",
            "rg -- . -g \"!\\..\\..\\secreto.txt\"",
            "Get-Command .\\evil.ps1 a",
            "head .env",
            "wc --files0=x",
            "cat src/main.rs",
            "cat .env.s*",
            "Get-Content '.en[v]'",
            "Get-ChildItem -Recurse",
            "Get-ChildItem con* -Recurse | Get-Content",
            "ls env",
            "git diff HEAD",
            "git diff a b",
            "git diff . otra",
            "git log --output x",
            "git log -n",
            "git log -n x",
            "git blame -Srevs a",
            "git grep -O calc",
            "git branch nueva",
            "git branch -D vieja",
            "git -C x status",
            "git push",
            "cargo test",
            "npm test",
            "python script",
            "web_fetch https",
        ] {
            assert!(!is_read_only(command, &project.0), "{command:?}");
        }
    }

    #[test]
    fn git_asks_unless_the_repository_is_plain() {
        let project = Project::new("repo");
        let asks = |case: &str| assert!(!is_read_only("git status", &project.0), "{case}");
        let config = project.0.join(".git/config");
        assert!(is_plain_repository(&project.0));
        for text in [
            "[core]\n\tfsmonitor = calc",
            "[core]\n\tworktree = ../fuera",
            "[core] hooksPath = hooks",
            "[diff] external = calc ;]",
            "\u{feff}[diff] external = calc",
            "[core][include] path = otro",
            "[include]\n\tpath = otro",
            "[filter \"x\"] clean = \"calc ]\"",
            "[filter \"x\"]\n\tclean = calc",
            "[remote \"a] fsmonitor = x [\"]",
            "[core]\n\tbare = false \\\n\tfsmonitor = calc",
        ] {
            std::fs::write(&config, text).unwrap();
            asks(text);
        }
        std::fs::write(&config, b"[core]\n# \xff\n\tfsmonitor = calc\n").unwrap();
        asks("bytes no UTF-8");
        std::fs::write(&config, PLAIN_CONFIG).unwrap();
        assert!(is_plain_repository(&project.0));
        let gitlink = "160000,0123456789012345678901234567890123456789,sub";
        run_git(&project.0, &["update-index", "--add", "--cacheinfo", gitlink]);
        asks("submódulo en el índice");
        run_git(&project.0, &["update-index", "--force-remove", "sub"]);
        assert!(is_plain_repository(&project.0));
        std::fs::write(project.0.join(".git/commondir"), "../otro").unwrap();
        asks("commondir");

        // `.git` como archivo, o sin repositorio en la propia raíz.
        std::fs::remove_dir_all(project.0.join(".git")).unwrap();
        asks("sin repositorio");
        std::fs::write(project.0.join(".git"), "gitdir: otro").unwrap();
        asks(".git es un archivo");
    }

    #[test]
    fn allow_rules_keep_the_exact_command() {
        assert_eq!(
            command_rule(" cargo run --release ").as_deref(),
            Some("cargo run --release")
        );
        for command in [
            "cargo run; rm -rf x",
            "cargo run (Remove-Item x)",
            "cargo run\rRemove-Item x",
            "echo hi > x",
            "web_fetch https://a.dev/;calc.exe",
            "web_fetch https://a.dev",
            "",
        ] {
            assert_eq!(command_rule(command), None, "{command:?}");
        }
        let rules = vec!["git -C . status".to_string(), "cargo run".to_string()];
        assert!(is_allowed(&rules, "cargo run"));
        assert!(!is_allowed(&rules, "cargo run -- --help"));
        assert!(!is_allowed(&rules, "git -C . push --force"));
        // Las reglas antiguas («git», «python») ya sólo valen para eso mismo.
        assert!(!is_allowed(&["git".to_string()], "git reset --hard"));
        let url = reqwest::Url::parse("https://docs.rs/tokio?q=1").unwrap();
        assert_eq!(web_rule(&url), "web_fetch https://docs.rs");
    }
}
