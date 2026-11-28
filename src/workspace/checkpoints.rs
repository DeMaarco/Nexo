//! Checkpoints del Modo Código: antes de escribir un archivo se guarda su
//! contenido anterior (y el nuevo) por llamada a herramienta. Así cada edición
//! se puede revertir, y también todas las de un turno, incluso tras reiniciar.
//!
//! Se guardan como JSON en `<datos>/checkpoints/<id de llamada>.json`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::providers::DiffLine;

static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Checkpoints ya leídos (con su diff), para no ir a disco en cada repintado.
static CACHE: LazyLock<Mutex<HashMap<String, Option<Arc<Cached>>>>> =
    LazyLock::new(Default::default);

/// Sube cada vez que se revierte algo: la UI refresca el árbol y el panel git.
static GENERATION: AtomicU64 = AtomicU64::new(0);

pub fn generation() -> u64 {
    GENERATION.load(Ordering::SeqCst)
}

pub struct Cached {
    pub checkpoint: Checkpoint,
    pub diff: Vec<DiffLine>,
}

/// Checkpoint de una llamada (desde la caché).
pub fn cached(call_id: &str) -> Option<Arc<Cached>> {
    let mut cache = CACHE.lock().unwrap();
    if let Some(entry) = cache.get(call_id) {
        return entry.clone();
    }
    let entry = get(call_id).map(|checkpoint| {
        let diff = crate::tools::code_harness::compute_diff(
            checkpoint.before.as_deref().unwrap_or(""),
            &checkpoint.after,
        );
        Arc::new(Cached { checkpoint, diff })
    });
    cache.insert(call_id.to_string(), entry.clone());
    entry
}

fn forget(call_id: &str) {
    CACHE.lock().unwrap().remove(call_id);
}

/// Fija la carpeta de checkpoints (una vez, al abrir el Modo Código).
pub fn init(dir: PathBuf) {
    let _ = std::fs::create_dir_all(&dir);
    if DIR.set(dir.clone()).is_ok() {
        // Los checkpoints guardan archivos enteros: se borran los de más de 30 días.
        std::thread::spawn(move || prune(&dir, std::time::Duration::from_secs(30 * 24 * 3600)));
    }
}

fn prune(dir: &Path, max_age: std::time::Duration) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > max_age);
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn dir() -> Option<&'static Path> {
    DIR.get().map(PathBuf::as_path)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    pub call_id: String,
    /// Turno del agente (un ejecutor por mensaje del usuario).
    pub turn: String,
    /// Carpeta del proyecto.
    pub root: String,
    /// Ruta absoluta y relativa del archivo.
    pub path: String,
    pub relative: String,
    /// Contenido anterior (`None` = el archivo no existía).
    pub before: Option<String>,
    pub after: String,
    pub created_at: String,
    #[serde(default)]
    pub reverted: bool,
}

fn file_name(call_id: &str) -> String {
    let safe: String = call_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    format!("{safe}.json")
}

fn location(call_id: &str) -> Option<PathBuf> {
    dir().map(|d| d.join(file_name(call_id)))
}

fn save(checkpoint: &Checkpoint) -> Result<(), String> {
    let path = location(&checkpoint.call_id).ok_or("Checkpoints sin inicializar")?;
    let json = serde_json::to_string(checkpoint).map_err(|e| e.to_string())?;
    std::fs::write(path, json).map_err(|e| e.to_string())?;
    forget(&checkpoint.call_id);
    Ok(())
}

/// Registra una edición a punto de escribirse.
pub fn record(
    call_id: &str,
    turn: &str,
    root: &Path,
    path: &Path,
    relative: &str,
    before: Option<&str>,
    after: &str,
) {
    let checkpoint = Checkpoint {
        call_id: call_id.to_string(),
        turn: turn.to_string(),
        root: root.to_string_lossy().into_owned(),
        path: path.to_string_lossy().into_owned(),
        relative: relative.to_string(),
        before: before.map(str::to_string),
        after: after.to_string(),
        created_at: chrono::Utc::now().to_rfc3339(),
        reverted: false,
    };
    let _ = save(&checkpoint);
}

pub fn get(call_id: &str) -> Option<Checkpoint> {
    let text = std::fs::read_to_string(location(call_id)?).ok()?;
    serde_json::from_str(&text).ok()
}

/// Todos los checkpoints de un proyecto, del más antiguo al más reciente.
pub fn for_root(root: &Path) -> Vec<Checkpoint> {
    let Some(dir) = dir() else {
        return Vec::new();
    };
    let root = root.to_string_lossy();
    let mut all: Vec<Checkpoint> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .filter_map(|text| serde_json::from_str::<Checkpoint>(&text).ok())
        .filter(|c| c.root == root)
        .collect();
    all.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    all
}

/// Ediciones sin revertir del último turno que cambió algo en el proyecto.
pub fn last_turn(root: &Path) -> Vec<Checkpoint> {
    let all = for_root(root);
    let Some(turn) = all.last().map(|c| c.turn.clone()) else {
        return Vec::new();
    };
    all.into_iter()
        .filter(|c| c.turn == turn && !c.reverted)
        .collect()
}

/// Deshace una edición: vuelve a dejar el archivo como estaba. Falla si el
/// archivo cambió después (hay que revertir antes las ediciones posteriores).
pub fn revert(call_id: &str) -> Result<Checkpoint, String> {
    let mut checkpoint = get(call_id).ok_or("No hay checkpoint para esta edición")?;
    if checkpoint.reverted {
        return Err("Esta edición ya está revertida".into());
    }
    let path = PathBuf::from(&checkpoint.path);
    let current = std::fs::read(&path)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned());
    if current.as_deref() != Some(checkpoint.after.as_str()) {
        return Err(format!(
            "{} cambió después de esta edición; revierte antes las posteriores",
            checkpoint.relative
        ));
    }
    match &checkpoint.before {
        Some(before) => std::fs::write(&path, before).map_err(|e| e.to_string())?,
        None => std::fs::remove_file(&path).map_err(|e| e.to_string())?,
    }
    checkpoint.reverted = true;
    save(&checkpoint)?;
    GENERATION.fetch_add(1, Ordering::SeqCst);
    Ok(checkpoint)
}

/// Deshace las ediciones dadas, de la más reciente a la más antigua.
/// Devuelve cuántas se revirtieron y los errores.
pub fn revert_all(checkpoints: &[Checkpoint]) -> (usize, Vec<String>) {
    let mut done = 0;
    let mut errors = Vec::new();
    for checkpoint in checkpoints.iter().rev() {
        match revert(&checkpoint.call_id) {
            Ok(_) => done += 1,
            Err(e) => errors.push(e),
        }
    }
    (done, errors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_and_revert_in_order() {
        let base = std::env::temp_dir().join(format!("nexo-ckpt-{}", std::process::id()));
        init(base.join("store"));
        let root = base.join("proj");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("a.txt");

        std::fs::write(&file, "uno").unwrap();
        record("c1", "t1", &root, &file, "a.txt", Some("uno"), "dos");
        std::fs::write(&file, "dos").unwrap();
        record("c2", "t1", &root, &file, "a.txt", Some("dos"), "tres");
        std::fs::write(&file, "tres").unwrap();
        let nuevo = root.join("b.txt");
        record("c3", "t1", &root, &nuevo, "b.txt", None, "hola");
        std::fs::write(&nuevo, "hola").unwrap();

        // La primera no se puede revertir sola: el archivo cambió después.
        assert!(revert("c1").is_err());
        let turn = last_turn(&root);
        assert_eq!(turn.len(), 3);
        let (done, errors) = revert_all(&turn);
        assert_eq!((done, errors.len()), (3, 0));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "uno");
        assert!(!nuevo.exists());
        assert!(last_turn(&root).is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }
}
