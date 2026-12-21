//! Lo que la interfaz guarda y consulta fuera del pipeline: la biblioteca de
//! shorts (todas las ejecuciones, no solo la ultima), los perfiles de ajustes y
//! los fotogramas de vista previa.

use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use serde_json::{json, Map, Value};

use crate::ffmpeg;
use crate::gui;

// ----------------------------------------------------------------------------
// Biblioteca de shorts
// ----------------------------------------------------------------------------

/// Una carpeta o un fichero que se puede pedir: solo letras, cifras y poco mas.
fn valid_part(part: &str) -> bool {
    !part.is_empty()
        && part != "."
        && part != ".."
        && !part.starts_with(' ')
        && part.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '-' | ' ' | '(' | ')'))
}

/// Todos los shorts de `base` y de sus subcarpetas directas (una por ejecucion),
/// los mas recientes primero. `id` es la ruta relativa a `base`.
pub fn scan_library(base: &Path) -> Vec<Value> {
    let mut folders: Vec<(String, PathBuf)> = vec![(String::new(), base.to_path_buf())];
    if let Ok(entries) = std::fs::read_dir(base) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() && valid_part(&name) {
                folders.push((name, path));
            }
        }
    }

    let mut all = Vec::new();
    for (name, path) in folders {
        for mut entry in gui::scan_output(&path) {
            let file = entry["fichero"].as_str().unwrap_or("").to_string();
            entry["carpeta"] = json!(name);
            entry["id"] = json!(if name.is_empty() { file.clone() } else { format!("{name}/{file}") });
            all.push(entry);
        }
    }
    all.sort_by(|a, b| {
        b["mtime"].as_u64().cmp(&a["mtime"].as_u64()).then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    });
    all
}

/// El video que corresponde a un `id` de la biblioteca, si es de verdad un short
/// dentro de `base`. Nunca sale de `base`.
pub fn resolve_short(base: &Path, id: &str) -> Option<PathBuf> {
    let parts: Vec<&str> = id.split('/').collect();
    if parts.is_empty() || parts.len() > 2 || !parts.iter().all(|p| valid_part(p)) {
        return None;
    }
    let file = parts.last()?.to_lowercase();
    if !(file.starts_with("short_") && file.ends_with(".mp4")) {
        return None;
    }
    let path = parts.iter().fold(base.to_path_buf(), |acc, p| acc.join(p));
    let (canonical, root) = (path.canonicalize().ok()?, base.canonicalize().ok()?);
    (canonical.starts_with(&root) && canonical.is_file() && !canonical.components().any(|c| c == Component::ParentDir)).then_some(canonical)
}

/// Borra un short y todo lo que lo acompana (`.json`, portada...). Devuelve
/// cuantos ficheros quitó.
pub fn delete_short(base: &Path, id: &str) -> Result<usize, String> {
    let video = resolve_short(base, id).ok_or("Ese short no existe.")?;
    let folder = video.parent().ok_or("Ese short no existe.")?.to_path_buf();
    let stem = video.file_stem().ok_or("Ese short no existe.")?.to_string_lossy().into_owned();
    let clean = stem.strip_prefix("short_").map(|n| format!("sin-subtitulos_{n}.mp4"));
    let mut removed = 0;
    for entry in std::fs::read_dir(&folder).map_err(|e| e.to_string())?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // Tambien la version anterior y la que va sin subtitulos.
        let own = name.strip_prefix(BACKUP).unwrap_or(&name);
        // `short_1.` y no `short_1`: que `short_10` no caiga con `short_1`.
        if own.starts_with(&format!("{stem}.")) || clean.as_deref() == Some(own) {
            std::fs::remove_file(entry.path()).map_err(|e| format!("No se pudo borrar {name}: {e}"))?;
            removed += 1;
        }
    }
    // La hoja de publicaciones se reconstruye con lo que queda.
    let sheet = folder.join("publicaciones.csv");
    if sheet.is_file() {
        let _ = std::fs::remove_file(&sheet);
        let _ = crate::exports::write_csv(&folder, "publicaciones.csv");
    }
    Ok(removed)
}

/// Prefijo de la version anterior de un short retocado. Con este nombre la
/// biblioteca y la hoja de publicaciones no la toman por otro short.
const BACKUP: &str = "anterior_";

/// Los ficheros de un short: el video y todo lo que lo acompana.
fn short_files(video: &Path) -> Vec<PathBuf> {
    let (Some(folder), Some(stem)) = (video.parent(), video.file_stem().map(|s| s.to_string_lossy().into_owned())) else { return Vec::new() };
    let clean = stem.strip_prefix("short_").map(|n| format!("sin-subtitulos_{n}.mp4"));
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    entries
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with(&format!("{stem}.")) || clean.as_deref() == Some(name.as_str())
        })
        .map(|e| e.path())
        .collect()
}

fn backup_of(file: &Path) -> Option<PathBuf> {
    Some(file.with_file_name(format!("{BACKUP}{}", file.file_name()?.to_string_lossy())))
}

/// Hay una version anterior a la que volver.
pub fn has_backup(video: &Path) -> bool {
    backup_of(video).is_some_and(|b| b.is_file())
}

/// Guarda el short tal como esta antes de rehacerlo (solo la ultima version).
pub fn backup_short(video: &Path) -> Result<(), String> {
    let folder = video.parent().ok_or("Ese short no existe.")?;
    // La copia es de este mismo video: el retoque anterior no llego a montarse.
    // Se deja como esta, que guarda el plan de antes de aquel intento.
    let print = |path: &Path| std::fs::metadata(path).ok().map(|m| (m.len(), m.modified().ok()));
    if backup_of(video).is_some_and(|backup| print(&backup).is_some() && print(&backup) == print(video)) {
        return Ok(());
    }
    let prefix = format!("{BACKUP}{}.", video.file_stem().unwrap_or_default().to_string_lossy());
    let clean = video.file_stem().and_then(|s| s.to_str()).and_then(|s| s.strip_prefix("short_")).map(|n| format!("{BACKUP}sin-subtitulos_{n}.mp4"));
    for entry in std::fs::read_dir(folder).map_err(|e| e.to_string())?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(&prefix) || clean.as_deref() == Some(name.as_str()) {
            std::fs::remove_file(entry.path()).map_err(|e| format!("No se pudo borrar {name}: {e}"))?;
        }
    }
    for file in short_files(video) {
        let target = backup_of(&file).ok_or("Nombre de fichero raro.")?;
        std::fs::copy(&file, &target).map_err(|e| format!("No se pudo guardar la versión anterior: {e}"))?;
    }
    Ok(())
}

/// Vuelve a la version de antes del ultimo retoque. Esa version deja de estar
/// guardada: deshacer es una vez por retoque.
pub fn undo_retouch(base: &Path, id: &str) -> Result<(), String> {
    let video = resolve_short(base, id).ok_or("Ese short no existe.")?;
    if !has_backup(&video) {
        return Err("Este short no tiene ningún retoque que deshacer.".into());
    }
    let folder = video.parent().ok_or("Ese short no existe.")?.to_path_buf();
    let stem = video.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let clean = stem.strip_prefix("short_").map(|n| format!("{BACKUP}sin-subtitulos_{n}.mp4"));
    let saved: Vec<PathBuf> = std::fs::read_dir(&folder)
        .map_err(|e| e.to_string())?
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with(&format!("{BACKUP}{stem}.")) || clean.as_deref() == Some(name.as_str())
        })
        .map(|e| e.path())
        .collect();
    for file in short_files(&video) {
        std::fs::remove_file(&file).map_err(|e| format!("No se pudo cambiar el short (¿lo tienes abierto?): {e}"))?;
    }
    for file in saved {
        let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
        std::fs::rename(&file, folder.join(name.strip_prefix(BACKUP).unwrap_or(&name))).map_err(|e| format!("No se pudo recuperar {name}: {e}"))?;
    }
    let sheet = folder.join("publicaciones.csv");
    if sheet.is_file() {
        let _ = std::fs::remove_file(&sheet);
        let _ = crate::exports::write_csv(&folder, "publicaciones.csv");
    }
    Ok(())
}

/// Cambia el titulo de publicacion de un short (el que se ve y se copia).
pub fn rename_short(base: &Path, id: &str, title: &str) -> Result<(), String> {
    let title = title.trim();
    if title.is_empty() {
        return Err("El título no puede estar vacío.".into());
    }
    let video = resolve_short(base, id).ok_or("Ese short no existe.")?;
    let sidecar = video.with_extension("json");
    let mut data: Value = std::fs::read_to_string(&sidecar).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_else(|| json!({}));
    if !data["publicacion"].is_object() {
        data["publicacion"] = json!({});
    }
    data["publicacion"]["title"] = json!(title.chars().take(120).collect::<String>());
    let text = serde_json::to_string_pretty(&data).map_err(|e| e.to_string())?;
    std::fs::write(&sidecar, text).map_err(|e| format!("No se pudo guardar el título: {e}"))?;
    if let Some(folder) = video.parent() {
        if folder.join("publicaciones.csv").is_file() {
            let _ = crate::exports::write_csv(folder, "publicaciones.csv");
        }
    }
    Ok(())
}

/// Sube un short a YouTube con su titulo, pie y hashtags, y apunta la
/// direccion en su .json para que la biblioteca la ensene.
pub fn upload_short(base: &Path, root: &Path, id: &str, privacy: &str, publish_at: Option<&str>, endpoints: &crate::youtube::Endpoints) -> Result<String, String> {
    let video = resolve_short(base, id).ok_or("Ese short no existe.")?;
    if let Some(at) = publish_at {
        let when = chrono::DateTime::parse_from_rfc3339(at).map_err(|_| "Esa fecha de publicación no es válida.")?;
        if when.timestamp() <= chrono::Local::now().timestamp() + 60 {
            return Err("La fecha de publicación tiene que ser futura.".into());
        }
    }
    let sidecar = video.with_extension("json");
    let mut data: Value = std::fs::read_to_string(&sidecar).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_else(|| json!({}));
    let publication = &data["publicacion"];
    let details = crate::youtube::Upload {
        title: publication["title"].as_str().unwrap_or("").to_string(),
        description: publication["description"].as_str().unwrap_or("").to_string(),
        tags: publication["hashtags"].as_array().map(|t| t.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default(),
        privacy: privacy.to_string(),
        publish_at: publish_at.map(str::to_string),
    };
    let url = crate::youtube::upload(root, &video, &details, endpoints).map_err(|e| e.to_string())?;
    // Subir tarda minutos: si entre tanto se ha cambiado el titulo, no se pisa.
    if let Some(now) = std::fs::read_to_string(&sidecar).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).filter(Value::is_object) {
        data = now;
    }
    data["youtube"] = json!({"url": url, "privacidad": details.snippet()["status"]["privacyStatus"], "programado": publish_at});
    let _ = std::fs::write(&sidecar, serde_json::to_string_pretty(&data).unwrap_or_default());
    Ok(url)
}

// ----------------------------------------------------------------------------
// Fotograma de vista previa
// ----------------------------------------------------------------------------

const PREVIEW_EXTENSIONS: [&str; 9] = ["mp4", "mkv", "webm", "mov", "m4v", "avi", "jpg", "jpeg", "png"];

/// Un fotograma JPEG pequeño de un video o imagen local. `None` si no se puede.
pub fn frame_jpeg(path: &Path) -> Option<Vec<u8>> {
    let ext = path.extension()?.to_string_lossy().to_lowercase();
    if !path.is_file() || !PREVIEW_EXTENSIONS.contains(&ext.as_str()) {
        return None;
    }
    // Un poco despues del principio (los primeros fotogramas suelen ser negros);
    // si el video es mas corto que eso, el primero.
    for seek in ["8", "0"] {
        let output = ffmpeg::command("ffmpeg")
            .args(["-v", "error", "-ss", seek, "-i"])
            .arg(path)
            .args(["-frames:v", "1", "-vf", "scale=540:-2", "-q:v", "5", "-f", "mjpeg", "-"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if output.status.success() && output.stdout.len() > 100 {
            return Some(output.stdout);
        }
    }
    None
}

// ----------------------------------------------------------------------------
// Perfiles de ajustes
// ----------------------------------------------------------------------------

const MAX_PROFILES: usize = 40;

fn profiles_path(root: &Path) -> PathBuf {
    root.join("profiles.json")
}

pub fn load_profiles(root: &Path) -> Map<String, Value> {
    std::fs::read_to_string(profiles_path(root))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn write_profiles(root: &Path, profiles: &Map<String, Value>) -> Result<(), String> {
    let path = profiles_path(root);
    let temp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(&Value::Object(profiles.clone())).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
    std::fs::write(&temp, text).map_err(|e| format!("No se pudo guardar el perfil: {e}"))?;
    std::fs::rename(&temp, &path).map_err(|e| format!("No se pudo guardar el perfil: {e}"))
}

pub fn save_profile(root: &Path, name: &str, data: &Value) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 40 {
        return Err("El nombre del perfil tiene que tener entre 1 y 40 letras.".into());
    }
    if !data.is_object() || data.to_string().len() > 20_000 {
        return Err("Los ajustes del perfil no son válidos.".into());
    }
    let mut profiles = load_profiles(root);
    if !profiles.contains_key(name) && profiles.len() >= MAX_PROFILES {
        return Err(format!("Ya hay {MAX_PROFILES} perfiles. Borra alguno antes de crear otro."));
    }
    profiles.insert(name.to_string(), data.clone());
    write_profiles(root, &profiles)
}

pub fn delete_profile(root: &Path, name: &str) -> Result<(), String> {
    let mut profiles = load_profiles(root);
    if profiles.remove(name).is_none() {
        return Err("Ese perfil no existe.".into());
    }
    write_profiles(root, &profiles)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn short(dir: &Path, n: u32, titulo: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(format!("short_{n}.mp4")), b"video").unwrap();
        std::fs::write(dir.join(format!("short_{n}.jpg")), b"portada").unwrap();
        std::fs::write(
            dir.join(format!("short_{n}.json")),
            json!({"publicacion": {"title": titulo, "hook": "g", "hashtags": ["a"], "description": "d"}, "fuente": {"marca": "1:00"}}).to_string(),
        )
        .unwrap();
    }

    #[test]
    fn borrar_un_short_se_lleva_todas_sus_versiones() {
        let dir = tempfile::tempdir().unwrap();
        for fichero in ["short_1.mp4", "short_1.json", "sin-subtitulos_1.mp4", "anterior_short_1.mp4", "anterior_sin-subtitulos_1.mp4", "short_10.mp4", "sin-subtitulos_10.mp4"] {
            std::fs::write(dir.path().join(fichero), b"v").unwrap();
        }
        delete_short(dir.path(), "short_1.mp4").unwrap();
        let mut quedan: Vec<String> = std::fs::read_dir(dir.path()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        quedan.sort();
        assert_eq!(quedan, ["short_10.mp4", "sin-subtitulos_10.mp4"]);
    }

    #[test]
    fn un_retoque_que_no_se_monto_no_estropea_la_copia_para_deshacer() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("short_1.mp4");
        let plan = dir.path().join("short_1.retoque.json");
        std::fs::write(&video, b"video").unwrap();
        std::fs::write(&plan, b"plan bueno").unwrap();
        backup_short(&video).unwrap();
        // Se guarda el cambio, el montaje falla, y se vuelve a intentar.
        std::fs::write(&plan, b"plan a medias").unwrap();
        backup_short(&video).unwrap();
        undo_retouch(dir.path(), "short_1.mp4").unwrap();
        assert_eq!(std::fs::read(&plan).unwrap(), b"plan bueno");
    }

    #[test]
    fn no_se_programa_con_una_fecha_rota_o_pasada() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("short_1.mp4"), b"v").unwrap();
        // Falla antes de tocar la red: los puntos de acceso no se llegan a usar.
        let puntos = crate::youtube::Endpoints::default();
        let subir = |fecha: &str| upload_short(dir.path(), dir.path(), "short_1.mp4", "private", Some(fecha), &puntos).unwrap_err();
        assert!(subir("el martes").contains("no es válida"));
        assert!(subir("2020-01-01T10:00:00.000Z").contains("futura"));
    }

    #[test]
    fn la_biblioteca_junta_todas_las_ejecuciones() {
        let dir = tempfile::tempdir().unwrap();
        short(dir.path(), 1, "suelto");
        short(&dir.path().join("pod-a_2026"), 1, "uno");
        short(&dir.path().join("pod-b_2026"), 2, "dos");
        std::fs::create_dir_all(dir.path().join("vacia")).unwrap();
        let lista = scan_library(dir.path());
        let ids: Vec<&str> = lista.iter().map(|e| e["id"].as_str().unwrap()).collect();
        assert_eq!(lista.len(), 3, "{ids:?}");
        assert!(ids.contains(&"short_1.mp4") && ids.contains(&"pod-a_2026/short_1.mp4") && ids.contains(&"pod-b_2026/short_2.mp4"));
        let uno = lista.iter().find(|e| e["id"] == "pod-a_2026/short_1.mp4").unwrap();
        assert_eq!(uno["carpeta"], "pod-a_2026");
        assert_eq!(uno["titulo"], "uno");
        assert!(uno["mtime"].as_u64().unwrap() > 0);
    }

    #[test]
    fn solo_se_resuelven_shorts_de_dentro() {
        let dir = tempfile::tempdir().unwrap();
        short(dir.path(), 1, "a");
        short(&dir.path().join("run"), 2, "b");
        assert!(resolve_short(dir.path(), "short_1.mp4").is_some());
        assert!(resolve_short(dir.path(), "run/short_2.mp4").is_some());
        for malo in ["", "../short_1.mp4", "run/../short_1.mp4", "a/b/short_1.mp4", "short_9.mp4", "run/otra.mp4", "C:/x/short_1.mp4", "short_1.json"] {
            assert!(resolve_short(dir.path(), malo).is_none(), "{malo}");
        }
    }

    #[test]
    fn borrar_quita_el_short_y_sus_acompanantes_pero_no_el_vecino() {
        let dir = tempfile::tempdir().unwrap();
        short(dir.path(), 1, "a");
        short(dir.path(), 10, "b");
        assert_eq!(delete_short(dir.path(), "short_1.mp4").unwrap(), 3);
        assert!(!dir.path().join("short_1.json").exists() && !dir.path().join("short_1.jpg").exists());
        assert!(dir.path().join("short_10.mp4").is_file() && dir.path().join("short_10.json").is_file(), "short_10 no es short_1");
        assert!(delete_short(dir.path(), "short_1.mp4").is_err(), "ya no existe");
    }

    #[test]
    fn renombrar_cambia_el_titulo_de_publicacion() {
        let dir = tempfile::tempdir().unwrap();
        short(dir.path(), 1, "viejo");
        rename_short(dir.path(), "short_1.mp4", "  Titulo nuevo ").unwrap();
        let lista = scan_library(dir.path());
        assert_eq!(lista[0]["titulo"], "Titulo nuevo");
        assert_eq!(lista[0]["gancho"], "g", "lo demas se conserva");
        assert!(rename_short(dir.path(), "short_1.mp4", "   ").is_err());
        assert!(rename_short(dir.path(), "short_7.mp4", "x").is_err());
    }

    #[test]
    fn los_perfiles_se_guardan_y_se_borran() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_profiles(dir.path()).is_empty());
        save_profile(dir.path(), "Humor", &json!({"clips": 5, "llm": true})).unwrap();
        save_profile(dir.path(), "Serio", &json!({"clips": 3})).unwrap();
        save_profile(dir.path(), "Humor", &json!({"clips": 7})).unwrap();
        let perfiles = load_profiles(dir.path());
        assert_eq!(perfiles.len(), 2);
        assert_eq!(perfiles["Humor"]["clips"], 7, "guardar con el mismo nombre sustituye");
        assert!(save_profile(dir.path(), "  ", &json!({})).is_err());
        assert!(save_profile(dir.path(), &"x".repeat(41), &json!({})).is_err());
        assert!(save_profile(dir.path(), "Mal", &json!("texto")).is_err());
        delete_profile(dir.path(), "Humor").unwrap();
        assert_eq!(load_profiles(dir.path()).len(), 1);
        assert!(delete_profile(dir.path(), "Humor").is_err());
    }

    #[test]
    fn sin_ffmpeg_o_con_un_fichero_raro_no_hay_fotograma() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"hola").unwrap();
        std::fs::write(dir.path().join("roto.mp4"), b"no es un video").unwrap();
        assert!(frame_jpeg(&dir.path().join("a.txt")).is_none(), "extension no permitida");
        assert!(frame_jpeg(&dir.path().join("no_existe.mp4")).is_none());
        assert!(frame_jpeg(&dir.path().join("roto.mp4")).is_none());
    }
}
