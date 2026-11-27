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

fn is_excluded_name(name: &str, is_dir: bool) -> bool {
    if is_dir {
        EXCLUDED_DIRS.contains(&name)
    } else {
        name == ".env" || name.starts_with(".env.")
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

    /// Resuelve una ruta existente dentro del workspace.
    pub fn resolve_existing(&self, requested: &str) -> Result<PathBuf, String> {
        let requested = requested.trim();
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
        // El ancestro existente más cercano debe seguir dentro de la raíz (evita symlinks).
        let mut ancestor = normalized.parent();
        while let Some(dir) = ancestor {
            if dir.exists() {
                let canonical = dir.canonicalize().map_err(|e| e.to_string())?;
                self.within_root(&canonical)?;
                break;
            }
            ancestor = dir.parent();
        }
        self.check_excluded(&normalized)?;
        Ok(normalized)
    }

    pub fn is_binary(path: &Path) -> bool {
        let Ok(mut file) = std::fs::File::open(path) else {
            return false;
        };
        let mut buffer = vec![0u8; BINARY_SNIFF_BYTES];
        let read = file.read(&mut buffer).unwrap_or(0);
        buffer[..read].contains(&0)
    }

    /// Lee un archivo de texto permitido.
    pub fn read_text(&self, requested: &str) -> Result<(PathBuf, String), String> {
        let path = self.resolve_existing(requested)?;
        if path.is_dir() {
            return Err(format!("{requested} es una carpeta"));
        }
        if Self::is_binary(&path) {
            return Err(format!("Archivo binario excluido: {requested}"));
        }
        let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
        Ok((path, String::from_utf8_lossy(&bytes).into_owned()))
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
