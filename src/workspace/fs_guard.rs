//! Bloqueo a la raíz del proyecto abierto e ignorados por defecto.
//!
//! Todas las rutas se canonicalizan y se valida que permanezcan estrictamente
//! dentro de la carpeta abierta. Se excluyen `.git/`, `target/`,
//! `node_modules/`, `.env` y los archivos binarios.

use std::io::Read;
use std::path::{Component, Path, PathBuf};

const EXCLUDED_DIRS: [&str; 3] = [".git", "target", "node_modules"];
const BINARY_SNIFF_BYTES: usize = 8000;

#[derive(Debug, Clone)]
pub struct FsGuard {
    root: PathBuf,
}

/// Entrada listada dentro del workspace (ruta relativa con `/`).
#[derive(Debug, Clone)]
pub struct WalkEntry {
    pub relative: String,
    pub absolute: PathBuf,
    pub is_dir: bool,
    pub depth: usize,
}

/// Nombre tal como lo entiende Windows: sin mayúsculas, sin flujo alternativo
/// (`nombre:flujo`) y sin los puntos o espacios finales, que el sistema ignora.
fn plain_name(name: &str) -> String {
    name.split(':')
        .next()
        .unwrap_or(name)
        .trim_end_matches(['.', ' '])
        .to_lowercase()
}

fn is_env_file(plain: &str) -> bool {
    plain == ".env" || plain.starts_with(".env.")
}

fn is_excluded_name(name: &str, is_dir: bool) -> bool {
    let name = plain_name(name);
    // `.git` también puede ser un archivo que apunta a otro repositorio.
    if name == ".git" {
        true
    } else if is_dir {
        EXCLUDED_DIRS.contains(&name.as_str())
    } else {
        is_env_file(&name)
    }
}

impl FsGuard {
    pub fn new(root: &Path) -> Result<Self, String> {
        let root = root
            .canonicalize()
            .map_err(|e| format!("No se pudo abrir la carpeta {}: {e}", root.display()))?;
        if !root.is_dir() {
            return Err(format!("{} no es una carpeta", root.display()));
        }
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Ruta relativa a la raíz, con separadores `/`.
    pub fn relative(&self, path: &Path) -> String {
        let rel = path.strip_prefix(&self.root).unwrap_or(path);
        let text = rel.to_string_lossy().replace('\\', "/");
        if text.is_empty() {
            ".".to_string()
        } else {
            text
        }
    }

    fn check_excluded(&self, absolute: &Path) -> Result<(), String> {
        let rel = absolute.strip_prefix(&self.root).unwrap_or(absolute);
        let components: Vec<_> = rel.components().collect();
        for (i, component) in components.iter().enumerate() {
            if let Component::Normal(name) = component {
                let name = name.to_string_lossy();
                let is_last = i + 1 == components.len();
                let is_dir = !is_last || absolute.is_dir();
                if is_excluded_name(&name, is_dir) {
                    return Err(format!(
                        "Ruta excluida por seguridad: {}",
                        self.relative(absolute)
                    ));
                }
            }
        }
        Ok(())
    }

    fn within_root(&self, path: &Path) -> Result<(), String> {
        if path.starts_with(&self.root) {
            Ok(())
        } else {
            Err(format!("Ruta fuera del workspace: {}", path.display()))
        }
    }

    /// Rutas de red o de dispositivo (`\\equipo\recurso`, `\/equipo`, `\\.\…`).
    /// Se miran sólo como texto: preguntar al disco si existen ya contactaría con
    /// el otro equipo y podría enviarle las credenciales de Windows.
    fn is_foreign(&self, requested: &str) -> bool {
        use std::path::Prefix;
        let path = Path::new(requested);
        match path.components().next() {
            Some(Component::Prefix(prefix)) => {
                !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
                    && !path.starts_with(&self.root)
            }
            _ => false,
        }
    }

    /// Ruta real a la que apunta `requested` (relativa o absoluta, exista o no):
    /// resuelve `..`, enlaces y nombres cortos de Windows. `None` si queda fuera
    /// de la raíz o no se puede saber con seguridad adónde lleva.
    fn locate(&self, requested: &str) -> Option<PathBuf> {
        let requested = requested.trim();
        if self.is_foreign(requested) {
            return None;
        }
        let path = Path::new(requested);
        let joined = if path.is_absolute() {
            path.to_path_buf()
        } else if path.has_root()
            || matches!(path.components().next(), Some(Component::Prefix(_)))
        {
            return None;
        } else {
            self.root.join(path)
        };
        let mut existing = PathBuf::new();
        for component in joined.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    if !existing.pop() {
                        return None;
                    }
                }
                other => existing.push(other.as_os_str()),
            }
        }
        // Se canonicaliza el antepasado que ya existe y se le añade el resto.
        let mut missing = Vec::new();
        while !existing.exists() {
            // Un enlace roto «no existe», pero escribir en él crearía su destino.
            if existing.symlink_metadata().is_ok() {
                return None;
            }
            missing.push(existing.file_name()?.to_string_lossy().into_owned());
            if !existing.pop() {
                return None;
            }
        }
        let mut resolved = existing.canonicalize().ok()?;
        for name in missing.iter().rev() {
            if name.contains(':') || name.ends_with(['.', ' ']) {
                return None;
            }
            resolved.push(name);
        }
        resolved.starts_with(&self.root).then_some(resolved)
    }

    /// ¿Es una ruta del proyecto que se puede escribir (ni fuera ni excluida)?
    pub fn allows_write(&self, requested: &str) -> bool {
        self.locate(requested)
            .is_some_and(|path| self.check_excluded(&path).is_ok())
    }

    /// ¿Es una ruta del proyecto que se puede leer sin preguntar? Quedan fuera
    /// `.git` y los archivos `.env`, que suelen guardar secretos.
    pub fn allows_read(&self, requested: &str) -> bool {
        self.locate(requested).is_some_and(|path| {
            path.strip_prefix(&self.root).is_ok_and(|rest| {
                rest.components().all(|c| {
                    let name = plain_name(&c.as_os_str().to_string_lossy());
                    name != ".git" && !is_env_file(&name)
                })
            })
        })
    }

    /// Resuelve una ruta existente dentro del workspace.
    pub fn resolve_existing(&self, requested: &str) -> Result<PathBuf, String> {
        let requested = requested.trim();
        if self.is_foreign(requested) {
            return Err(format!("Ruta de red o de dispositivo no permitida: {requested}"));
        }
        let candidate = if requested.is_empty() || requested == "." {
            self.root.clone()
        } else {
            self.root.join(requested)
        };
        let canonical = candidate
            .canonicalize()
            .map_err(|_| format!("No existe: {requested}"))?;
        self.within_root(&canonical)?;
        self.check_excluded(&canonical)?;
        Ok(canonical)
    }

    /// Resuelve una ruta (posiblemente nueva) para escritura dentro del workspace.
    pub fn resolve_for_write(&self, requested: &str) -> Result<PathBuf, String> {
        let requested = requested.trim();
        if requested.is_empty() {
            return Err("Ruta vacía".into());
        }
        if self.is_foreign(requested) {
            return Err(format!("Ruta de red o de dispositivo no permitida: {requested}"));
        }
        let candidate = self.root.join(requested);
        if candidate.exists() {
            let resolved = self.resolve_existing(requested)?;
            if resolved.is_dir() {
                return Err(format!("{requested} es una carpeta"));
            }
            return Ok(resolved);
        }
        // Normalización léxica: no se permite escapar de la raíz con `..`.
        let mut normalized = self.root.clone();
        for component in Path::new(requested).components() {
            match component {
                Component::Normal(part) => normalized.push(part),
                Component::CurDir => {}
                Component::ParentDir => {
                    if !normalized.pop() {
                        return Err("Ruta inválida".into());
                    }
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err(format!("Ruta absoluta no permitida: {requested}"));
                }
            }
        }
        self.within_root(&normalized)?;
        // La ruta real (con enlaces y nombres cortos resueltos) es la que se
        // comprueba y se escribe.
        let resolved = self
            .locate(&normalized.to_string_lossy())
            .ok_or_else(|| format!("Ruta no permitida: {requested}"))?;
        self.check_excluded(&resolved)?;
        Ok(resolved)
    }

    pub fn is_binary(path: &Path) -> bool {
        let Ok(mut file) = std::fs::File::open(path) else {
            return false;
        };
        let mut buffer = vec![0u8; BINARY_SNIFF_BYTES];
        let read = file.read(&mut buffer).unwrap_or(0);
        buffer[..read].contains(&0)
    }

    /// Lee un archivo de texto permitido. Los bytes que no sean UTF-8 se
    /// muestran como «�»: sirve para leer, no para volver a guardar.
    pub fn read_text(&self, requested: &str) -> Result<(PathBuf, String), String> {
        let (path, bytes) = self.read_bytes(requested)?;
        Ok((path, String::from_utf8_lossy(&bytes).into_owned()))
    }

    /// Como `read_text`, para archivos que se van a modificar: exige UTF-8
    /// válido, porque si no al guardar se perderían las tildes y las eñes.
    pub fn read_text_for_edit(&self, requested: &str) -> Result<(PathBuf, String), String> {
        let (path, bytes) = self.read_bytes(requested)?;
        let text = String::from_utf8(bytes).map_err(|_| {
            format!(
                "{requested} no está en UTF-8 (quizá usa Windows-1252). No se ha modificado: \
                 editarlo estropearía las tildes y las eñes. Pide al usuario que lo convierta \
                 a UTF-8."
            )
        })?;
        Ok((path, text))
    }

    fn read_bytes(&self, requested: &str) -> Result<(PathBuf, Vec<u8>), String> {
        let path = self.resolve_existing(requested)?;
        if path.is_dir() {
            return Err(format!("{requested} es una carpeta"));
        }
        if Self::is_binary(&path) {
            return Err(format!("Archivo binario excluido: {requested}"));
        }
        let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
        Ok((path, bytes))
    }

    /// Recorre archivos visibles (respeta `.gitignore` y las exclusiones por defecto).
    pub fn walk(&self, start: &Path, max_entries: usize) -> Vec<WalkEntry> {
        let mut entries = Vec::new();
        let walker = ignore::WalkBuilder::new(start)
            .hidden(false)
            .git_ignore(true)
            .require_git(false)
            .sort_by_file_name(|a, b| a.cmp(b))
            .filter_entry(|entry| {
                let is_dir = entry.file_type().is_some_and(|t| t.is_dir());
                !is_excluded_name(&entry.file_name().to_string_lossy(), is_dir)
            })
            .build();
        for entry in walker.flatten() {
            if entry.depth() == 0 {
                continue;
            }
            let path = entry.path().to_path_buf();
            let is_dir = entry.file_type().is_some_and(|t| t.is_dir());
            if !is_dir && Self::is_binary(&path) {
                continue;
            }
            let depth = path
                .strip_prefix(&self.root)
                .map(|p| p.components().count().saturating_sub(1))
                .unwrap_or(0);
            entries.push(WalkEntry {
                relative: self.relative(&path),
                absolute: path,
                is_dir,
                depth,
            });
            if entries.len() >= max_entries {
                break;
            }
        }
        entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn network_paths_are_rejected_without_touching_them() {
        let guard = FsGuard::new(&std::env::temp_dir()).unwrap();
        // Primero la comprobación de texto: si fallara, no se sigue.
        let paths = [
            r"\\nexo.invalid\recurso\x",
            r"\/nexo.invalid\recurso\x",
            "//nexo.invalid/recurso/x",
            r"\\?\UNC\nexo.invalid\recurso",
            r"\\.\PhysicalDrive0",
        ];
        for path in paths {
            assert!(guard.is_foreign(path), "{path}");
        }
        for path in paths {
            for result in [guard.resolve_existing(path), guard.resolve_for_write(path)] {
                assert!(result.unwrap_err().starts_with("Ruta de red"), "{path}");
            }
            assert!(!guard.allows_read(path) && !guard.allows_write(path), "{path}");
        }
        assert!(!guard.is_foreign("src/a.rs"));
        assert!(!guard.is_foreign(&guard.root().to_string_lossy()));
    }

    #[test]
    fn excluded_names_cannot_be_disguised() {
        let dir = std::env::temp_dir().join(format!("nexo-guard-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(".git/hooks")).unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let guard = FsGuard::new(&dir).unwrap();
        for path in [
            ".git",
            ".GIT",
            ".git/hooks/pre-commit",
            ".GIT/hooks/post-index-change",
            ".Git/config",
            ".git./hooks/pre-commit",
            ".git /hooks/pre-commit",
            "src/../.GIT/hooks/x",
            "nuevo/.GIT/config",
            ".ENV",
            ".env.",
            ".env::$DATA",
            "src/.Env.local",
            "../fuera.txt",
        ] {
            assert!(guard.resolve_for_write(path).is_err(), "{path}");
            assert!(!guard.allows_write(path), "{path}");
        }
        // El nombre corto de Windows apunta a la misma carpeta, si el disco lo crea.
        if dir.join("GIT~1").exists() {
            assert!(guard.resolve_for_write("GIT~1/hooks/x").is_err());
        }
        assert!(guard.resolve_for_write("src/nuevo.rs").is_ok());
        assert!(guard.resolve_for_write(".github/workflows/ci.yml").is_ok());
        assert!(guard.allows_write(&dir.join("src/otro.rs").to_string_lossy()));
        assert!(guard.allows_read("src"));
        assert!(!guard.allows_read(".git/config"));
        assert!(!guard.allows_read(".env"));
        assert!(!guard.allows_read(&dir.join("..").to_string_lossy()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
