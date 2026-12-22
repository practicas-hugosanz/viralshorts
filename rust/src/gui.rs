//! Interfaz visual de viralshorts.
//!
//! Levanta un servidor local y abre el navegador. Se eligio navegador en vez de
//! una ventana de escritorio por una razon concreta: asi se pueden VER los
//! shorts generados dentro de la propia interfaz, que es justo lo que se quiere
//! comprobar. El dialogo para elegir ficheros si es nativo, porque el navegador
//! no puede darle a la pagina la ruta real de un fichero local.
//!
//! El trabajo va por una cola: se pueden dejar preparados varios podcast y se
//! montan uno detras de otro. Y hay dos formas de lanzarlo:
//!
//!   - directa:  buscar los momentos y montar los shorts del tiron.
//!   - revisada: buscar los momentos, verlos, quitar los que no valgan, corregir
//!               titulos y ganchos, y montar solo los que se han marcado.
//!
//! Es el mismo `web/index.html` de siempre y las mismas rutas `/api/*`. Cada
//! trabajo se lanza como un proceso aparte (este mismo ejecutable) para poder
//! pararlo entero, ffmpeg incluido.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::config::Config;
use crate::ffmpeg;
use crate::pipeline;
use crate::plan;
use crate::{channels, download, fonts, library, progress, setup, update, youtube};

pub const DEFAULT_PORT: u16 = 8760;
const INDEX_HTML: &str = include_str!("../../web/index.html");
const SETUP_HTML: &str = include_str!("../../web/setup.html");
const EVENT_PREFIX: &str = "@@VS ";

/// Nombres con los que el navegador puede llegar legitimamente a este servidor.
/// Cualquier otro (un dominio atacante que resuelva a 127.0.0.1: DNS rebinding)
/// se rechaza antes de mirar nada mas.
const ALLOWED_HOSTS: [&str; 3] = ["127.0.0.1", "localhost", "[::1]"];

pub fn host_allowed(header: &str) -> bool {
    let host = header.trim().to_lowercase();
    let name = if host.starts_with('[') {
        host.split(']').next().map(|h| format!("{h}]")).unwrap_or_default()
    } else {
        host.rsplit_once(':').map_or(host.clone(), |(name, _)| name.to_string())
    };
    ALLOWED_HOSTS.contains(&name.as_str())
}

// ----------------------------------------------------------------------------
// Ajustes que la interfaz puede tocar
// ----------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Kind {
    Int,
    Ratio,
    Color,
    Text,
    Browser,
    /// Un modelo de voz de la lista (o vacio).
    Model,
    /// Texto libre y largo (vocabulario, correcciones), sin saltos de linea.
    Long,
    /// Una de estas opciones.
    Choice(&'static [&'static str]),
    /// Verdadero o falso.
    Flag,
    /// Un numero entre dos limites.
    Float(f64, f64),
    /// Formato del video: 9:16, 4:5 o 1:1 (cambia ancho y alto).
    Format,
}

/// La lista es cerrada a proposito: el navegador no decide que ajuste del
/// pipeline se cambia, solo elige entre estos.
const STYLE_FIELDS: [(&str, &str, Kind); 52] = [
    ("font_name", "subtitles.font_name", Kind::Text),
    ("font_size", "subtitles.font_size", Kind::Int),
    ("color_active", "subtitles.color_active", Kind::Color),
    ("position", "subtitles.vertical_position_ratio", Kind::Ratio),
    ("words", "subtitles.max_words_per_group", Kind::Int),
    ("hook_size", "hook.font_size", Kind::Int),
    ("max_height", "download.max_height", Kind::Int),
    ("workers", "output.render_workers", Kind::Int),
    ("encoder", "output.hardware_encoder", Kind::Text),
    ("cookies", "download.cookies_from_browser", Kind::Browser),
    ("refine", "transcribe.refine_model", Kind::Model),
    ("vocab", "transcribe.initial_prompt", Kind::Long),
    ("corrections", "transcribe.corrections", Kind::Long),
    ("layout_mode", "layout.mode", Kind::Choice(&["stack", "full", "fit", "center", "duo", "stream"])),
    ("color_second", "subtitles.color_second", Kind::Color),
    ("translate", "subtitles.translate_to", Kind::Choice(&["", "en", "es", "fr", "pt", "de", "it"])),
    ("top_ratio", "layout.top_ratio", Kind::Ratio),
    ("swap", "layout.swap", Kind::Flag),
    ("sub_style", "subtitles.style", Kind::Choice(&["classic", "box", "marker", "neon", "minimal"])),
    ("logo", "brand.logo", Kind::Long),
    ("logo_pos", "brand.position", Kind::Choice(&["tl", "tr", "bl", "br"])),
    ("logo_size", "brand.scale", Kind::Ratio),
    ("logo_opacity", "brand.opacity", Kind::Ratio),
    ("handle", "brand.handle", Kind::Text),
    ("bar", "progress_bar.enabled", Kind::Flag),
    ("bar_pos", "progress_bar.position", Kind::Choice(&["top", "bottom"])),
    ("bar_color", "progress_bar.color", Kind::Color),
    ("music", "audio.music", Kind::Long),
    ("music_volume", "audio.music_volume", Kind::Ratio),
    ("music_duck", "audio.music_duck", Kind::Flag),
    ("format", "layout.format", Kind::Format),
    ("sfx", "audio.sfx", Kind::Flag),
    ("emojis", "subtitles.emojis", Kind::Flag),
    ("subs", "subtitles.enabled", Kind::Flag),
    ("hook", "hook.enabled", Kind::Flag),
    ("export_srt", "output.export_srt", Kind::Flag),
    ("export_clean", "output.export_clean", Kind::Flag),
    ("censor_beep", "audio.censor_beep", Kind::Flag),
    ("cover_text", "output.cover_text", Kind::Flag),
    ("bg_start", "background.start", Kind::Choice(&["sequence", "random"])),
    ("bg_speed", "background.speed", Kind::Float(0.5, 2.0)),
    ("bg_blur", "background.blur", Kind::Ratio),
    ("bg_dim", "background.dim", Kind::Float(0.0, 0.6)),
    ("endcard", "end_card.enabled", Kind::Flag),
    ("endcard_text", "end_card.text", Kind::Text),
    ("hook_pos", "hook.position", Kind::Choice(&["auto", "top", "middle", "bottom"])),
    ("hook_color", "hook.color", Kind::Color),
    ("hook_time", "hook.duration", Kind::Float(1.5, 8.0)),
    ("trim_burned", "subtitles.trim_burned", Kind::Flag),
    ("llm_provider", "llm.provider", Kind::Choice(&["claude", "local"])),
    ("llm_url", "llm.local_url", Kind::Long),
    ("llm_model", "llm.local_model", Kind::Long),
];

/// Navegadores de los que yt-dlp sabe leer las cookies.
const BROWSERS: [&str; 7] = ["chrome", "edge", "firefox", "brave", "opera", "vivaldi", "chromium"];

/// (ajuste, valor) del estilo de subtitulos que venga del formulario.
pub fn style_pairs(form: &Value) -> Vec<(String, Value)> {
    let style = &form["style"];
    let mut pairs = Vec::new();
    for (key, setting, kind) in STYLE_FIELDS {
        let raw = &style[key];
        if raw.is_null() || raw.as_str() == Some("") {
            continue;
        }
        let number = || match raw {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        };
        // El formato cambia dos ajustes a la vez.
        if let Kind::Format = kind {
            let height = match raw.as_str().map(str::trim) {
                Some("9:16") => Some(1920),
                Some("4:5") => Some(1350),
                Some("1:1") => Some(1080),
                _ => None,
            };
            if let Some(height) = height {
                pairs.push(("layout.width".to_string(), json!(1080)));
                pairs.push(("layout.height".to_string(), json!(height)));
            }
            continue;
        }
        let value = match kind {
            Kind::Float(min, max) => number().map(|n| json!((n.clamp(min, max) * 1000.0).round() / 1000.0)),
            Kind::Format => None,
            Kind::Int => number().map(|n| json!(n.trunc() as i64)),
            Kind::Ratio => number().map(|n| json!((n.clamp(0.0, 1.0) * 1000.0).round() / 1000.0)),
            Kind::Color => {
                let text = raw.as_str().unwrap_or("").trim();
                let valid = text.len() == 7 && text.starts_with('#') && text[1..].chars().all(|c| c.is_ascii_hexdigit());
                valid.then(|| json!(text.to_uppercase()))
            }
            Kind::Text => Some(json!(raw.as_str().unwrap_or("").trim().chars().take(60).collect::<String>())),
            Kind::Model => {
                let name = raw.as_str().unwrap_or("").trim();
                (name.is_empty() || setup::MODELS.iter().any(|(m, _)| *m == name)).then(|| json!(name))
            }
            Kind::Long => Some(json!(raw.as_str().unwrap_or("").chars().map(|c| if c == '\n' || c == '\r' { ';' } else { c }).filter(|c| !c.is_control()).take(600).collect::<String>().trim())),
            Kind::Choice(options) => raw.as_str().map(|o| o.trim().to_lowercase()).filter(|o| options.contains(&o.as_str())).map(|o| json!(o)),
            Kind::Flag => match raw {
                Value::Bool(b) => Some(json!(*b)),
                Value::String(text) if text == "true" || text == "false" => Some(json!(text == "true")),
                _ => None,
            },
            Kind::Browser => raw.as_str().map(|b| b.trim().to_lowercase()).filter(|b| BROWSERS.contains(&b.as_str())).map(|b| json!(b)),
        };
        if let Some(value) = value {
            pairs.push((setting.to_string(), value));
        }
    }
    pairs
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn form_number(form: &Value, key: &str) -> Option<f64> {
    match &form[key] {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// Argumentos del pipeline para buscar (y montar) los clips.
pub fn build_command(form: &Value) -> Vec<String> {
    let text = |key: &str| form[key].as_str().unwrap_or("").to_string();
    let mut args = vec!["--podcast".to_string(), text("podcast"), "--background".into(), text("background")];

    if truthy(&form["config"]) {
        args.extend(["--config".into(), text("config")]);
    }
    for (flag, key, integer) in [
        ("--clips", "clips", true),
        ("--min-duration", "min_duration", false),
        ("--max-duration", "max_duration", false),
        ("--beam", "beam", true),
        ("--regions", "regions", true),
    ] {
        if truthy(&form[key]) {
            if let Some(n) = form_number(form, key) {
                args.extend([flag.to_string(), if integer { (n.trunc() as i64).to_string() } else { format!("{n:?}") }]);
            }
        }
    }
    for (flag, key) in [("--head-skip", "head_skip"), ("--tail-skip", "tail_skip")] {
        if !form[key].is_null() && form[key].as_str() != Some("") {
            if let Some(n) = form_number(form, key) {
                args.extend([flag.to_string(), format!("{n:?}")]);
            }
        }
    }
    for (flag, key) in [("--output", "output"), ("--model", "model"), ("--language", "language")] {
        if truthy(&form[key]) {
            args.extend([flag.to_string(), text(key)]);
        }
    }

    for (flag, key) in [
        ("--no-llm", "llm"),
        ("--no-reframe", "reframe"),
        ("--no-zoom", "zoom"),
        ("--no-jumpcuts", "jumpcuts"),
        ("--full-transcript", "prescan"),
        ("--no-title-card", "title_card"),
        ("--no-context", "context"),
        ("--no-censor", "censor"),
    ] {
        // Un interruptor ausente cuenta como encendido.
        let on = if form.get(key).is_none() { true } else { truthy(&form[key]) };
        if !on {
            args.push(flag.to_string());
        }
    }

    keep_source_arg(form, &mut args);
    for (setting, value) in style_pairs(form) {
        args.extend(["--set".to_string(), format!("{setting}={}", value_text(&value))]);
    }

    if truthy(&form["prepare"]) {
        args.push("--prepare".into());
    } else if let Some(moments) = moments_arg(&form["moments"]) {
        args.extend(["--moments".into(), moments]);
    } else if truthy(&form["plan_out"]) {
        args.extend(["--plan-out".into(), text("plan_out")]);
        if truthy(&form["propose"]) {
            if let Some(n) = form_number(form, "propose") {
                args.extend(["--propose".into(), (n.trunc() as i64).to_string()]);
            }
        }
    } else if truthy(&form["dry_run"]) {
        args.push("--dry-run".into());
    }
    args
}

/// Los trozos elegidos a mano (`[[inicio, fin], ...]`) como los pide
/// `--moments`. Los que no tienen sentido se quedan fuera.
pub fn moments_arg(value: &Value) -> Option<String> {
    let parts: Vec<String> = value
        .as_array()?
        .iter()
        .filter_map(|pair| Some((pair.get(0)?.as_f64()?, pair.get(1)?.as_f64()?)))
        .filter(|(start, end)| start.is_finite() && end.is_finite() && *start >= 0.0 && end - start >= 1.0)
        .map(|(start, end)| format!("{start:.2}-{end:.2}"))
        .collect();
    (!parts.is_empty()).then(|| parts.join(","))
}

/// Rehacer un short retocado desde «Mis shorts».
pub fn remake_command(form: &Value) -> Vec<String> {
    let mut args = vec!["--remake".to_string(), value_text(&form["remake"])];
    keep_source_arg(form, &mut args);
    cookies_arg(form, &mut args);
    args
}

/// Montar los clips marcados de un plan ya revisado.
pub fn plan_command(form: &Value) -> Vec<String> {
    let mut args = vec!["--from-plan".to_string(), value_text(&form["from_plan"])];
    if let Some(only) = form["only"].as_array().filter(|o| !o.is_empty()) {
        let numbers: Vec<String> = only.iter().filter_map(|n| n.as_f64()).map(|n| (n.trunc() as i64).to_string()).collect();
        args.extend(["--only".into(), numbers.join(",")]);
    }
    if truthy(&form["output"]) {
        args.extend(["--output".into(), value_text(&form["output"])]);
    }
    keep_source_arg(form, &mut args);
    cookies_arg(form, &mut args);
    args
}

/// Rehacer puede tener que descargar otra vez el video, y YouTube pedir que se
/// haya iniciado sesion: valen las cookies de ahora, no las de cuando se monto.
fn cookies_arg(form: &Value, args: &mut Vec<String>) {
    for (setting, value) in style_pairs(&json!({"style": {"cookies": form["cookies"]}})) {
        args.extend(["--set".to_string(), format!("{setting}={}", value_text(&value))]);
    }
}

/// "Borrar el video descargado al terminar" viene encendido de serie: solo
/// hace falta decir algo cuando el usuario lo apaga.
fn keep_source_arg(form: &Value, args: &mut Vec<String>) {
    if form.get("delete_source").is_some_and(|v| !v.is_null() && !truthy(v)) {
        args.extend(["--set".into(), "output.delete_source=off".into()]);
    }
}

// ----------------------------------------------------------------------------
// Procesos
// ----------------------------------------------------------------------------

/// Un trabajo en marcha. Es un trait para probar la cola sin lanzar nada.
pub trait Process: Send {
    /// Llama a `on_line` con cada linea que el proceso escribe por stderr.
    fn read_lines(&mut self, on_line: &mut dyn FnMut(String));
    /// Espera a que termine y devuelve el codigo de salida.
    fn wait(&mut self) -> i32;
    /// Como pararlo desde otro hilo, con todo lo que haya lanzado.
    fn killer(&self) -> Box<dyn Fn() + Send + Sync>;
}

pub type Spawner = Arc<dyn Fn(&[String], &Path) -> std::io::Result<Box<dyn Process>> + Send + Sync>;

struct ChildProcess {
    child: std::process::Child,
}

impl Process for ChildProcess {
    fn read_lines(&mut self, on_line: &mut dyn FnMut(String)) {
        if let Some(stderr) = self.child.stderr.take() {
            for line in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
                on_line(String::from_utf8_lossy(&line).trim_end_matches('\r').to_string());
            }
        }
    }

    fn wait(&mut self) -> i32 {
        self.child.wait().ok().and_then(|s| s.code()).unwrap_or(-1)
    }

    fn killer(&self) -> Box<dyn Fn() + Send + Sync> {
        let pid = self.child.id();
        Box::new(move || kill_tree(pid))
    }
}

/// Mata el proceso y todos sus hijos (ffmpeg incluido). En Windows `/T` es la
/// unica forma fiable: no hay grupos de procesos que se puedan senalar.
fn kill_tree(pid: u32) {
    if cfg!(windows) {
        let _ = ffmpeg::command("taskkill").args(["/F", "/T", "/PID", &pid.to_string()]).output();
    } else {
        let _ = Command::new("kill").args(["-TERM", &format!("-{pid}")]).output();
        let _ = Command::new("kill").args(["-TERM", &pid.to_string()]).output();
    }
}

/// Este mismo ejecutable, con los argumentos del pipeline.
pub fn real_spawner() -> Spawner {
    Arc::new(|args, cwd| {
        let exe = std::env::current_exe()?;
        let child = ffmpeg::command(exe)
            .args(args)
            .current_dir(cwd)
            .env("VIRALSHORTS_PROGRESS", "json")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        Ok(Box::new(ChildProcess { child }) as Box<dyn Process>)
    })
}

// ----------------------------------------------------------------------------
// Estado del trabajo en curso
// ----------------------------------------------------------------------------

struct State {
    status: String, // idle | running | done | error | stopped
    stage: String,
    log: Vec<String>,
    clips: Vec<Value>,
    results: Vec<Value>,
    notices: Vec<Value>,
    /// Ultimas frases transcritas, para quien abre la ventana a mitad.
    live: Vec<Value>,
    output_dir: PathBuf,
    /// Carpeta de la que cuelgan las de cada ejecucion: la biblioteca la recorre.
    base_dir: PathBuf,
    plan_path: Option<PathBuf>,
    plan_clips: Vec<Value>,
    /// Podcast preparado para elegir los trozos a mano (el evento "fuente").
    source: Option<Value>,
    /// El trabajo en marcha solo prepara un podcast para elegir a mano.
    preparing: bool,
    /// Si lo que se prepara es para retocar un short: su id en la biblioteca.
    retouching: Option<String>,
    pending: Vec<Value>,
    killer: Option<Box<dyn Fn() + Send + Sync>>,
    /// Hay un proceso vivo. No es lo mismo que "running": al pulsar Detener el
    /// estado cambia en el acto, pero el proceso tarda en morir, y lanzar otro
    /// en ese hueco los pondria a pelearse por la carpeta de trabajo.
    busy: bool,
    /// Lo que se pidio en el trabajo en marcha.
    current: Option<Value>,
    /// Lo que se pidio en el ultimo que fallo, para poder repetirlo.
    failed: Option<Value>,
}

/// La ejecucion en marcha, mas la cola de las que esperan.
pub struct Job {
    root: PathBuf,
    spawner: Spawner,
    state: Mutex<State>,
    subscribers: Mutex<Vec<Sender<Value>>>,
    /// Pausa entre un trabajo y el siguiente de la cola, para que el cerrojo
    /// de work/ se suelte.
    handoff: Duration,
}

impl Job {
    pub fn new(root: &Path, spawner: Spawner) -> Arc<Self> {
        Self::with_handoff(root, spawner, Duration::from_millis(400))
    }

    pub fn with_handoff(root: &Path, spawner: Spawner, handoff: Duration) -> Arc<Self> {
        let mut state = empty_state();
        state.output_dir = latest_run_dir(&root.join("output"));
        state.base_dir = last_output_dir(root).unwrap_or_else(|| configured_output_dir(root));
        Arc::new(Self { root: root.to_path_buf(), spawner, state: Mutex::new(state), subscribers: Mutex::new(Vec::new()), handoff })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    // -- difusion de eventos ----------------------------------------------------
    pub fn subscribe(&self) -> Receiver<Value> {
        let (tx, rx) = mpsc::channel();
        self.subscribers.lock().unwrap().push(tx);
        rx
    }

    pub fn publish(&self, event: Value) {
        // Un cliente que se fue se quita; uno lento no frena al pipeline.
        self.subscribers.lock().unwrap().retain(|tx| tx.send(event.clone()).is_ok());
    }

    pub fn snapshot(&self) -> Value {
        let state = self.lock();
        json!({
            "status": state.status,
            "stage": state.stage,
            "log": state.log[state.log.len().saturating_sub(400)..],
            "clips": state.clips,
            "results": state.results,
            "notices": state.notices,
            "live": state.live,
            "output_dir": state.output_dir.to_string_lossy(),
            "plan": plan_summary(&state),
            "fuente": state.source,
            "elegir": state.preparing,
            "queue": queue_summary(&state),
            "env": environment(&self.root),
        })
    }

    pub fn status(&self) -> String {
        self.lock().status.clone()
    }

    /// Hay un proceso vivo, aunque ya se le haya dicho que pare.
    pub fn busy(&self) -> bool {
        self.lock().busy
    }

    /// El short de este plan se esta rehaciendo o espera en la cola para ello.
    pub fn is_remaking(&self, plan: &Path) -> bool {
        let plan = plan.to_string_lossy();
        let state = self.lock();
        state.current.iter().chain(&state.pending).any(|item| item["remake"].as_str() == Some(&*plan))
    }

    pub fn output_dir(&self) -> PathBuf {
        self.lock().output_dir.clone()
    }

    pub fn base_dir(&self) -> PathBuf {
        self.lock().base_dir.clone()
    }

    pub fn set_base_dir(&self, dir: PathBuf) {
        self.lock().base_dir = dir;
    }

    pub fn set_output_dir(&self, dir: PathBuf) {
        self.lock().output_dir = dir;
    }

    pub fn plan_path(&self) -> Option<PathBuf> {
        self.lock().plan_path.clone()
    }

    /// El podcast preparado para elegir a mano, si lo hay.
    pub fn source(&self) -> Option<Value> {
        self.lock().source.clone()
    }

    /// Cierra el editor de trozos: el podcast deja de ofrecerse.
    pub fn close_source(&self) {
        self.lock().source = None;
    }

    pub fn plan_summary(&self) -> Option<Value> {
        plan_summary(&self.lock())
    }

    pub fn set_plan(&self, path: PathBuf, clips: Vec<Value>) {
        let mut state = self.lock();
        // Sin anunciarlo: quien guarda ya recibe los clips en la respuesta, y un
        // evento "plan" repintaria la pagina encima de lo que se este escribiendo.
        state.plan_path = Some(path);
        state.plan_clips = clips;
    }

    pub fn pending_len(&self) -> usize {
        self.lock().pending.len()
    }

    /// Quita de la cola el trabajo `n` (1 = el siguiente en salir).
    pub fn remove_pending(&self, n: usize) -> bool {
        let mut state = self.lock();
        if n == 0 || n > state.pending.len() {
            return false;
        }
        state.pending.remove(n - 1);
        let queue = queue_summary(&state);
        drop(state);
        self.publish(json!({"type": "queue", "queue": queue}));
        true
    }

    /// Adelanta (`delta` < 0) o atrasa (`delta` > 0) el trabajo `n` de la cola.
    pub fn move_pending(&self, n: usize, delta: i64) -> bool {
        let mut state = self.lock();
        let len = state.pending.len();
        let target = n as i64 - 1 + delta.signum();
        if n == 0 || n > len || target < 0 || target >= len as i64 {
            return false;
        }
        state.pending.swap(n - 1, target as usize);
        let queue = queue_summary(&state);
        drop(state);
        self.publish(json!({"type": "queue", "queue": queue}));
        true
    }

    /// Para solo el trabajo en marcha; lo que espera en la cola sigue su curso.
    pub fn stop_current(&self) {
        let killer = {
            let mut state = self.lock();
            if state.status == "running" {
                state.status = "stopped".into();
                state.killer.take()
            } else {
                None
            }
        };
        if let Some(kill) = killer {
            kill();
            let mut state = self.lock();
            self.push_log(&mut state, "-- saltado por el usuario --".into());
        }
    }

    pub fn clear_queue(&self) {
        self.lock().pending.clear();
        self.publish(json!({"type": "queue", "queue": []}));
    }

    // -- ciclo de vida --------------------------------------------------------------
    /// Lanza el trabajo, o lo deja en la cola si hay otro en marcha. Decidir
    /// "arranco o encolo" y pasar al siguiente se hace con el mismo cerrojo: si
    /// entre las dos cosas se colara otra peticion, vería el estado libre y
    /// lanzaria su trabajo a la vez que el que sale de la cola.
    pub fn enqueue(self: &Arc<Self>, form: Value) -> Value {
        let mut state = self.lock();
        if state.busy {
            state.pending.push(form);
            let queue = queue_summary(&state);
            let position = state.pending.len();
            drop(state);
            self.publish(json!({"type": "queue", "queue": queue}));
            return json!({"ok": true, "encolado": true, "posicion": position});
        }
        self.start(&mut state, form);
        json!({"ok": true, "encolado": false})
    }

    /// Repite el ultimo trabajo que fallo, ahora con las cookies de un navegador.
    pub fn retry(self: &Arc<Self>, cookies: &str) -> Option<Value> {
        let mut form = self.lock().failed.take()?;
        form["cookies"] = json!(cookies);
        if !form["style"].is_object() {
            form["style"] = json!({});
        }
        form["style"]["cookies"] = json!(cookies);
        Some(self.enqueue(form))
    }

    fn start(self: &Arc<Self>, state: &mut State, form: Value) {
        state.busy = true;
        state.current = Some(form.clone());
        state.status = "running".into();
        state.stage = "preparando".into();
        state.log.clear();
        state.clips.clear();
        state.results.clear();
        state.notices.clear();
        state.live.clear();
        state.base_dir = match form["output"].as_str().filter(|o| !o.is_empty()) {
            Some(output) => {
                let output = PathBuf::from(output);
                if output.is_absolute() { output } else { self.root.join(output) }
            }
            None => configured_output_dir(&self.root),
        };
        state.output_dir = state.base_dir.clone();
        remember_output_dir(&self.root, &state.base_dir);

        let args = if truthy(&form["remake"]) {
            remake_command(&form)
        } else if truthy(&form["from_plan"]) {
            plan_command(&form)
        } else {
            // Un plan nuevo invalida el anterior: los clips que se ven en
            // pantalla tienen que ser los de esta ejecucion.
            state.plan_path = form["plan_out"].as_str().filter(|p| !p.is_empty()).map(PathBuf::from);
            state.plan_clips.clear();
            // Montar los trozos elegidos cierra el editor; preparar otro
            // podcast lo sustituye cuando llega su "fuente".
            if form["moments"].is_array() || truthy(&form["prepare"]) {
                state.source = None;
            }
            build_command(&form)
        };

        state.preparing = truthy(&form["prepare"]) && !truthy(&form["from_plan"]) && !truthy(&form["remake"]);
        state.retouching = form["retoque"].as_str().filter(|_| state.preparing).map(str::to_string);
        let queue = queue_summary(state);
        self.publish(json!({
            "type": "job", "status": "running", "queue": queue, "elegir": state.preparing,
            "podcast": form["podcast"], "trozos": form["moments"].as_array().map_or(0, Vec::len),
        }));
        self.push_log(state, format!("$ {}", args.join(" ")));

        match (self.spawner)(&args, &self.root) {
            Ok(process) => {
                state.killer = Some(process.killer());
                let job = self.clone();
                std::thread::spawn(move || job.pump(process));
            }
            Err(error) => {
                // Sin esto el estado se quedaba en "running" para siempre y la
                // cola no volvia a arrancar nada.
                state.status = "error".into();
                state.busy = false;
                state.failed = state.current.take();
                self.push_log(state, format!("No se pudo lanzar el pipeline: {error}"));
                let queue = queue_summary(state);
                self.publish(json!({"type": "job", "status": "error", "code": Value::Null, "queue": queue}));
            }
        }
    }

    /// Para lo que haya en marcha, con todo lo que haya lanzado.
    pub fn stop(&self) {
        let killer = {
            let mut state = self.lock();
            if !state.pending.is_empty() {
                state.pending.clear();
                drop(state);
                self.publish(json!({"type": "queue", "queue": []}));
                state = self.lock();
            }
            if state.status == "running" {
                state.status = "stopped".into();
                state.killer.take()
            } else {
                None
            }
        };
        if let Some(kill) = killer {
            kill();
            let mut state = self.lock();
            self.push_log(&mut state, "-- detenido por el usuario --".into());
        }
    }

    /// Lee stderr del pipeline y lo reparte a los navegadores conectados.
    fn pump(self: Arc<Self>, mut process: Box<dyn Process>) {
        process.read_lines(&mut |line| {
            if let Some(payload) = line.strip_prefix(EVENT_PREFIX) {
                self.handle_event(payload);
            } else if !line.trim().is_empty() {
                let mut state = self.lock();
                self.push_log(&mut state, line);
            }
        });
        let code = process.wait();

        // Todo el relevo bajo el cerrojo, como se explica en `enqueue`.
        let mut state = self.lock();
        if state.status != "stopped" {
            state.status = if code == 0 { "done".into() } else { "error".into() };
        }
        state.killer = None;
        state.busy = false;
        let form = state.current.take();
        if state.status == "error" {
            state.failed = form;
        }
        let (status, queue) = (state.status.clone(), queue_summary(&state));
        self.publish(json!({"type": "job", "status": status, "code": code, "queue": queue}));

        // Siguiente de la cola. Si el usuario ha pulsado Detener, la cola ya
        // esta vacia y aqui no arranca nada.
        if !state.pending.is_empty() {
            std::thread::sleep(self.handoff);
            let next = state.pending.remove(0);
            self.start(&mut state, next);
        }
    }

    fn handle_event(&self, payload: &str) {
        let Ok(mut event) = serde_json::from_str::<Value>(payload) else { return };
        {
            let mut state = self.lock();
            match event["type"].as_str().unwrap_or("") {
                "stage" => {
                    state.stage = event["label"].as_str().filter(|l| !l.is_empty()).or(event["stage"].as_str()).unwrap_or("").to_string();
                }
                "clips" => state.clips = event["clips"].as_array().cloned().unwrap_or_default(),
                "clip_done" => state.results.push(event.clone()),
                "aviso" => state.notices.push(event.clone()),
                "texto" => {
                    state.live.push(event.clone());
                    if state.live.len() > 40 {
                        state.live.remove(0);
                    }
                }
                // Carpeta de esta ejecucion: de ahi salen los videos que se ven.
                "salida" => {
                    if let Some(ruta) = event["ruta"].as_str() {
                        state.output_dir = PathBuf::from(ruta);
                    }
                }
                "plan" => {
                    state.plan_path = event["ruta"].as_str().map(PathBuf::from);
                    state.plan_clips = event["clips"].as_array().cloned().unwrap_or_default();
                }
                "fuente" => {
                    // Preparado para retocar un short: el editor se abre en ese modo.
                    if let Some(id) = &state.retouching {
                        event["retoque"] = json!(id);
                    }
                    state.source = Some(event.clone());
                }
                _ => {}
            }
        }
        self.publish(event);
    }

    fn push_log(&self, state: &mut State, line: String) {
        state.log.push(line.clone());
        if state.log.len() > 2000 {
            state.log.drain(..500);
        }
        self.publish(json!({"type": "log", "line": line}));
    }
}

fn empty_state() -> State {
    State {
        status: "idle".into(),
        stage: String::new(),
        log: Vec::new(),
        clips: Vec::new(),
        results: Vec::new(),
        notices: Vec::new(),
        live: Vec::new(),
        output_dir: PathBuf::from("output"),
        base_dir: PathBuf::from("output"),
        plan_path: None,
        plan_clips: Vec::new(),
        source: None,
        preparing: false,
        retouching: None,
        pending: Vec::new(),
        killer: None,
        busy: false,
        current: None,
        failed: None,
    }
}

fn plan_summary(state: &State) -> Option<Value> {
    state.plan_path.as_ref().map(|p| json!({"ruta": p.to_string_lossy(), "clips": state.plan_clips}))
}

fn queue_summary(state: &State) -> Value {
    Value::Array(
        state
            .pending
            .iter()
            .enumerate()
            .map(|(i, item)| {
                json!({
                    "n": i + 1,
                    "podcast": item["podcast"].as_str().unwrap_or(""),
                    "clips": item["clips"].as_i64().unwrap_or(0),
                    "revisar": truthy(&item["review"]),
                    "elegir": truthy(&item["prepare"]),
                    "rehacer": truthy(&item["remake"]),
                    "retocando": item["retoque"].is_string(),
                    "trozos": item["moments"].as_array().map_or(0, Vec::len),
                })
            })
            .collect(),
    )
}

// ----------------------------------------------------------------------------
// Entorno y ficheros
// ----------------------------------------------------------------------------

fn has_shorts(folder: &Path) -> bool {
    std::fs::read_dir(folder).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            let name = e.file_name().to_string_lossy().to_lowercase();
            name.starts_with("short_") && name.ends_with(".mp4")
        })
    })
}

/// Carpeta de la ultima ejecucion con shorts (o `base` si no hay ninguna).
pub fn latest_run_dir(base: &Path) -> PathBuf {
    if has_shorts(base) || !base.is_dir() {
        return base.to_path_buf();
    }
    let newest = std::fs::read_dir(base)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && has_shorts(p))
        .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok());
    newest.unwrap_or_else(|| base.to_path_buf())
}

/// Carpeta de salida de `config.yaml` (o `output` junto al programa).
pub fn configured_output_dir(root: &Path) -> PathBuf {
    let config = root.join("config.yaml");
    let dir = Config::load(config.is_file().then_some(config.as_path())).map(|c| c.output.dir).unwrap_or_else(|_| "output".into());
    let dir = PathBuf::from(if dir.is_empty() { "output".to_string() } else { dir });
    if dir.is_absolute() { dir } else { root.join(dir) }
}

/// Donde se apunta la carpeta de salida del ultimo trabajo.
fn output_note(root: &Path) -> PathBuf {
    root.join("work").join("ultima_salida.txt")
}

/// La carpeta elegida en la interfaz solo viaja con cada trabajo: sin apuntarla,
/// al volver a abrir la aplicacion «Mis shorts» salia vacio.
fn last_output_dir(root: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(output_note(root)).ok()?;
    Some(PathBuf::from(text.trim())).filter(|dir| dir.is_absolute() && dir.is_dir())
}

fn remember_output_dir(root: &Path, dir: &Path) {
    let note = output_note(root);
    if let Some(folder) = note.parent() {
        let _ = std::fs::create_dir_all(folder);
    }
    if let Err(error) = std::fs::write(&note, dir.to_string_lossy().as_bytes()) {
        log::debug!("No se pudo apuntar la carpeta de salida: {error}");
    }
}

/// Lo que la interfaz necesita para avisar ANTES de fallar a mitad. Enterarse de
/// que falta ffmpeg, la clave de Claude o la fuente de los subtitulos cuando
/// llevas veinte minutos transcribiendo es la peor forma posible de enterarse.
pub fn environment(root: &Path) -> Value {
    let config = root.join("config.yaml");
    let font = Config::load(config.is_file().then_some(config.as_path())).map(|c| c.subtitles.font_name).unwrap_or_else(|_| "Arial Black".into());
    let font_ok = fonts::is_available(&font, None);
    let has_key = ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"].iter().any(|k| std::env::var(k).is_ok_and(|v| !v.is_empty()));
    json!({
        "ffmpeg": ffmpeg::which("ffmpeg").is_some(),
        "has_api_key": has_key,
        "font": font,
        "font_ok": font_ok,
        "font_alternative": if font_ok { String::new() } else { fonts::suggest_alternative(&font) },
        "version": update::CURRENT,
        "nvidia": nvidia_present(),
        "cuda_engine": setup::cuda_installed(root),
        // Hay tarjeta grafica aprovechable y aun no tiene su motor: la interfaz lo ofrece.
        "gpu_offer": setup::gpu_engine_for_this_pc().is_some() && !setup::gpu_engine_installed(root),
        "gpu_ready": setup::gpu_engine_installed(root),
        "gpu_kind": match setup::gpu_engine_for_this_pc() { Some(setup::Tool::WhisperCuda) => "nvidia", Some(_) => "vulkan", None => "" },
        "output_dir": configured_output_dir(root).to_string_lossy(),
    })
}

/// Hay una tarjeta NVIDIA. Se pregunta una sola vez: `environment` se calcula
/// en cada estado que se manda a la interfaz.
pub fn nvidia_present() -> bool {
    crate::transcribe::nvidia_present()
}

/// Shorts ya generados en la carpeta de salida, con sus metadatos.
pub fn scan_output(folder: &Path) -> Vec<Value> {
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut videos: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
            name.starts_with("short_") && name.ends_with(".mp4")
        })
        .collect();
    videos.sort_by_key(|video| crate::exports::short_order(video));

    videos
        .into_iter()
        .map(|video| {
            let mut entry = json!({
                "fichero": video.file_name().unwrap_or_default().to_string_lossy(),
                "ruta": video.to_string_lossy(),
                "titulo": "", "gancho": "", "pie": "",
                "mtime": video.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs()),
            });
            if let Some(data) = std::fs::read_to_string(video.with_extension("json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
                let publicacion = &data["publicacion"];
                let tags: Vec<String> = publicacion["hashtags"].as_array().map(|t| t.iter().filter_map(Value::as_str).map(|t| format!("#{t}")).collect()).unwrap_or_default();
                let description = publicacion["description"].as_str().unwrap_or("");
                let caption = if tags.is_empty() { description.to_string() } else { format!("{description}\n\n{}", tags.join(" ")) };
                entry["titulo"] = json!(publicacion["title"].as_str().unwrap_or(""));
                entry["gancho"] = json!(publicacion["hook"].as_str().unwrap_or(""));
                entry["pie"] = json!(caption.trim());
                entry["marca"] = json!(data["fuente"]["marca"].as_str().unwrap_or(""));
                entry["youtube"] = json!(data["youtube"]["url"].as_str().unwrap_or(""));
                entry["programado"] = json!(data["youtube"]["programado"].as_str().unwrap_or(""));
                entry["retocable"] = json!(pipeline::retouch_path(&video).is_file());
                entry["deshacer"] = json!(library::has_backup(&video));
            }
            entry
        })
        .collect()
}

/// Titulo y duracion de una URL, SIN descargar el video. Sirve para que la
/// interfaz confirme que lo pegado es lo que se cree, antes de gastar veinte
/// minutos en el video equivocado.
pub fn probe_title(url: &str, cache: &Mutex<HashMap<String, Value>>) -> Value {
    let url = url.trim();
    if url.is_empty() {
        return json!({"ok": false, "error": "sin url"});
    }
    if let Some(hit) = cache.lock().unwrap().get(url) {
        return hit.clone();
    }

    let local = Path::new(url);
    let answer = if local.is_file() {
        json!({"ok": true, "title": local.file_stem().unwrap_or_default().to_string_lossy(), "source": "archivo"})
    } else if let Some(exe) = ffmpeg::which("yt-dlp") {
        let output = ffmpeg::command(exe)
            .args(["--ignore-config", "--no-warnings", "--no-playlist", "--skip-download", "--flat-playlist", "--dump-single-json", "--", url])
            .stdin(Stdio::null())
            .output();
        match output {
            Ok(out) if out.status.success() => match serde_json::from_slice::<Value>(&out.stdout) {
                Ok(mut info) => {
                    if info["_type"] == "playlist" {
                        info = info["entries"].as_array().and_then(|e| e.iter().find(|x| !x.is_null()).cloned()).unwrap_or(Value::Null);
                    }
                    json!({
                        "ok": true,
                        "title": info["title"].as_str().unwrap_or(""),
                        "uploader": info["uploader"].as_str().or(info["channel"].as_str()).unwrap_or(""),
                        "duration": info["duration"].as_f64().unwrap_or(0.0),
                        "source": "youtube",
                    })
                }
                Err(e) => json!({"ok": false, "error": e.to_string()}),
            },
            // No es un error del que haya que avisar: la interfaz simplemente
            // se queda sin titulo y sigue mostrando el enlace.
            Ok(out) => json!({"ok": false, "error": String::from_utf8_lossy(&out.stderr).chars().take(200).collect::<String>()}),
            Err(e) => json!({"ok": false, "error": e.to_string()}),
        }
    } else {
        return json!({"ok": false, "error": "falta yt-dlp"});
    };

    // Un fallo no se recuerda: puede ser la conexion, y a la siguiente ir bien.
    if answer["ok"] == true {
        cache.lock().unwrap().insert(url.to_string(), answer.clone());
    }
    answer
}

fn new_plan_path(root: &Path) -> PathBuf {
    let folder = root.join("work").join("plans");
    let _ = std::fs::create_dir_all(&folder);
    folder.join(format!("plan_{}.json", chrono::Local::now().format("%Y%m%d_%H%M%S")))
}

// ----------------------------------------------------------------------------
// Aplicacion y servidor HTTP
// ----------------------------------------------------------------------------

pub struct App {
    pub token: String,
    pub root: PathBuf,
    pub job: Arc<Job>,
    titles: Mutex<HashMap<String, Value>>,
    /// Dialogo de ficheros del sistema. None = no disponible (y en pruebas).
    picker: Option<Box<dyn Fn(&str) -> Option<String> + Send + Sync>>,
    /// Instalacion de las herramientas (primer arranque, motor de GPU).
    setup: Arc<setup::Shared>,
    /// Con true, mientras falten herramientas la pagina principal es la de
    /// instalacion. En las pruebas va apagado.
    setup_required: bool,
    /// Actualizaciones: estado, donde mirar, y como lanzar el instalador y
    /// cerrar la aplicacion (inyectables para las pruebas).
    updates: Arc<update::Shared>,
    update_url: String,
    run_installer: Arc<dyn Fn(&Path) -> std::io::Result<()> + Send + Sync>,
    quit: Arc<dyn Fn() + Send + Sync>,
}

impl App {
    pub fn new(root: &Path, spawner: Spawner) -> Arc<Self> {
        let job = Job::new(root, spawner);
        let job_to_stop = job.clone();
        Arc::new(Self {
            token: new_token(),
            root: root.to_path_buf(),
            job,
            titles: Mutex::new(HashMap::new()),
            picker: Some(Box::new(native_picker)),
            setup: Arc::new(Mutex::new(setup::State::default())),
            setup_required: true,
            updates: Arc::new(Mutex::new(update::State::default())),
            update_url: update::manifest_url(),
            run_installer: Arc::new(update::launch_installer),
            // Un trabajo a medias no se queda huerfano al cerrar para actualizar.
            quit: Arc::new(move || {
                job_to_stop.stop();
                std::process::exit(0);
            }),
        })
    }

    pub fn with_job(root: &Path, job: Arc<Job>, token: &str) -> Arc<Self> {
        Arc::new(Self {
            token: token.to_string(),
            root: root.to_path_buf(),
            job,
            titles: Mutex::new(HashMap::new()),
            picker: None,
            setup: Arc::new(Mutex::new(setup::State::default())),
            setup_required: false,
            updates: Arc::new(Mutex::new(update::State::default())),
            update_url: String::new(),
            run_installer: Arc::new(|_| Ok(())),
            quit: Arc::new(|| {}),
        })
    }

    /// Mira en segundo plano si hay una version nueva.
    fn start_update_check(&self) {
        let (state, url) = (self.updates.clone(), self.update_url.clone());
        std::thread::spawn(move || update::run_check(&state, &url, update::CURRENT));
    }

    /// Baja e instala la version que se ofrece, si no hay un trabajo en marcha.
    fn start_update_install(&self) -> Result<(), String> {
        const BUSY: &str = "Hay un trabajo en marcha. Espera a que termine (o detenlo) y actualiza despues.";
        if self.job.busy() {
            return Err(BUSY.into());
        }
        let (state, launch, quit, job) = (self.updates.clone(), self.run_installer.clone(), self.quit.clone(), self.job.clone());
        std::thread::spawn(move || {
            // La descarga tarda: si entre tanto ha empezado un trabajo, no se corta.
            let launch = |installer: &Path| if job.busy() { Err(std::io::Error::other(BUSY)) } else { launch(installer) };
            update::run_install(&state, &launch, &*quit)
        });
        Ok(())
    }

    /// Lanza la instalacion de lo que falte (o del motor de GPU) en un hilo.
    /// Devuelve false si ya hay otra en marcha. El estado queda en "instalando"
    /// antes de volver: si no, la interfaz podia leer el "Listo" de la anterior.
    fn start_setup(&self, tools: Vec<setup::Tool>) -> bool {
        if !setup::begin(&self.setup) {
            return false;
        }
        let (root, state) = (self.root.clone(), self.setup.clone());
        std::thread::spawn(move || setup::install_begun(&root, &tools, &state));
        true
    }
}

/// 16 bytes aleatorios en base64 de URL, como `secrets.token_urlsafe(16)`.
pub fn new_token() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("el sistema da bytes aleatorios");
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |acc, (i, b)| acc | (*b as u32) << (16 - 8 * i));
        let symbols = chunk.len() + 1;
        for i in 0..symbols {
            out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

fn native_picker(kind: &str) -> Option<String> {
    let path = if kind == "folder" {
        rfd::FileDialog::new().set_title("Elige la carpeta de salida").pick_folder()
    } else if kind == "audio" {
        rfd::FileDialog::new().set_title("Elige la música").add_filter("Audio", &["mp3", "wav", "m4a", "aac", "ogg", "flac"]).pick_file()
    } else if kind == "image" {
        rfd::FileDialog::new().set_title("Elige tu logo").add_filter("Imágenes", &["png", "jpg", "jpeg", "webp"]).pick_file()
    } else {
        rfd::FileDialog::new().set_title("Elige un video").add_filter("Videos", &["mp4", "mkv", "webm", "mov", "m4v", "avi"]).add_filter("Todos", &["*"]).pick_file()
    };
    path.map(|p| p.to_string_lossy().into_owned())
}

struct Request {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn url_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => match ((bytes[i + 1] as char).to_digit(16), (bytes[i + 2] as char).to_digit(16)) {
                (Some(high), Some(low)) => {
                    out.push((high * 16 + low) as u8);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            other => out.push(other),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    stream.set_read_timeout(Some(Duration::from_secs(30))).ok()?;
    let mut reader = BufReader::new(stream.try_clone().ok()?);

    let mut head = String::new();
    reader.read_line(&mut head).ok()?;
    let mut parts = head.split_whitespace();
    let (method, target) = (parts.next()?.to_string(), parts.next()?.to_string());

    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if headers.len() > 100 {
            return None;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_lowercase(), value.trim().to_string());
        }
    }

    let length: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    if length > 8 * 1024 * 1024 {
        return None;
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).ok()?;

    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path.to_string(), query.to_string()),
        None => (target.clone(), String::new()),
    };
    let query = query
        .split('&')
        .filter(|kv| !kv.is_empty())
        .filter_map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            Some((url_decode(k), url_decode(v)))
        })
        .fold(HashMap::new(), |mut map, (k, v)| {
            map.entry(k).or_insert(v);
            map
        });
    Some(Request { method, path, query, headers, body })
}

fn respond(stream: &mut TcpStream, status: u16, headers: &[(&str, String)], body: &[u8]) {
    let reason = match status {
        200 => "OK",
        206 => "Partial Content",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        416 => "Range Not Satisfiable",
        _ => "Error",
    };
    let mut head = format!("HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes()).and_then(|_| stream.write_all(body)).and_then(|_| stream.flush());
}

fn respond_json(stream: &mut TcpStream, status: u16, payload: &Value) {
    respond(stream, status, &[("Content-Type", "application/json; charset=utf-8".into()), ("Cache-Control", "no-store".into())], payload.to_string().as_bytes());
}

fn respond_error(stream: &mut TcpStream, status: u16, message: &str) {
    respond(stream, status, &[("Content-Type", "text/plain; charset=utf-8".into())], message.as_bytes());
}

/// Host de este equipo Y token, para TODO: paginas, datos y videos. Con solo el
/// token en las peticiones POST, una web atacante que resolviera su dominio a
/// 127.0.0.1 (DNS rebinding) podia pedir `/`, leer el token incrustado en la
/// pagina y despues lanzar procesos.
fn allowed(app: &App, request: &Request, stream: &mut TcpStream) -> bool {
    if !host_allowed(request.headers.get("host").map_or("", String::as_str)) {
        respond_error(stream, 403, "host no permitido");
        return false;
    }
    let expected = app.token.as_bytes();
    let given = [request.headers.get("x-vs-token").map(String::as_str), request.query.get("t").map(String::as_str)];
    if !given.iter().flatten().any(|g| constant_time_eq(g.as_bytes(), expected)) {
        respond_error(stream, 403, "falta el token: abre la direccion completa que sale en la consola");
        return false;
    }
    true
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn handle_connection(app: &Arc<App>, mut stream: TcpStream) {
    let Some(request) = read_request(&mut stream) else { return };
    if !allowed(app, &request, &mut stream) {
        return;
    }
    match request.method.as_str() {
        "GET" => handle_get(app, &request, stream),
        "POST" => handle_post(app, &request, &mut stream),
        _ => respond_error(&mut stream, 404, "no encontrado"),
    }
}

fn handle_get(app: &Arc<App>, request: &Request, mut stream: TcpStream) {
    match request.path.as_str() {
        "/" => {
            // Sin las herramientas no hay nada que hacer: primero se instalan.
            let page = if app.setup_required && !setup::missing(&app.root).is_empty() { SETUP_HTML } else { INDEX_HTML };
            respond(
                &mut stream,
                200,
                &[("Content-Type", "text/html; charset=utf-8".into()), ("Cache-Control", "no-store".into())],
                page.replace("__TOKEN__", &app.token).as_bytes(),
            )
        }
        "/api/models" => respond_json(&mut stream, 200, &setup::models_json(&app.root)),
        "/api/setup" => respond_json(&mut stream, 200, &app.setup.lock().unwrap_or_else(|e| e.into_inner()).to_json(&app.root)),
        "/api/update" => respond_json(&mut stream, 200, &app.updates.lock().unwrap_or_else(|e| e.into_inner()).to_json()),
        "/api/state" => respond_json(&mut stream, 200, &app.job.snapshot()),
        "/api/events" => serve_events(app, stream),
        "/api/video" => serve_file(app, request.query.get("f").map_or("", String::as_str), request, &mut stream),
        "/api/source" => serve_source(app, request, &mut stream),
        "/api/source/info" => source_info(app, &mut stream),
        "/api/preview.jpg" => stream_file(&crate::preview::image_path(&app.root), request, &mut stream),
        "/api/existing" => respond_json(&mut stream, 200, &json!({"results": library::scan_library(&app.job.base_dir())})),
        "/api/profiles" => respond_json(&mut stream, 200, &json!({"profiles": library::load_profiles(&app.root)})),
        "/api/frame" => serve_frame(request.query.get("src").map_or("", String::as_str), &mut stream),
        "/api/image" => serve_image(request.query.get("src").map_or("", String::as_str), &mut stream),
        "/api/reveal" => reveal(app, request, &mut stream),
        "/api/youtube" => respond_json(&mut stream, 200, &youtube::status(&app.root)),
        "/api/channels" => respond_json(&mut stream, 200, &json!({"channels": channels::summary(&app.root)})),
        "/api/short/retoque" => {
            let (status, payload) = retouch_info(&app.job.base_dir(), request.query.get("id").map_or("", String::as_str));
            respond_json(&mut stream, status, &payload)
        }
        _ => respond_error(&mut stream, 404, "no encontrado"),
    }
}

/// Una imagen local (el logo) tal cual, para la vista previa. Solo formatos de
/// imagen y de hasta 8 MB.
fn serve_image(source: &str, stream: &mut TcpStream) {
    let path = Path::new(source);
    let mime = match path.extension().map(|e| e.to_string_lossy().to_lowercase()).as_deref() {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        _ => return respond_error(stream, 400, "formato no admitido"),
    };
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() <= 8 * 1024 * 1024 => match std::fs::read(path) {
            Ok(bytes) => respond(stream, 200, &[("Content-Type", mime.into()), ("Cache-Control", "private, max-age=60".into())], &bytes),
            Err(_) => respond_error(stream, 404, "no encontrado"),
        },
        _ => respond_error(stream, 404, "no encontrado"),
    }
}

/// Un fotograma de un video o imagen local, para la vista previa.
fn serve_frame(source: &str, stream: &mut TcpStream) {
    match library::frame_jpeg(Path::new(source)) {
        Some(jpeg) => respond(stream, 200, &[("Content-Type", "image/jpeg".into()), ("Cache-Control", "private, max-age=300".into())], &jpeg),
        None => respond_error(stream, 404, "sin fotograma"),
    }
}

fn serve_events(app: &Arc<App>, mut stream: TcpStream) {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nCache-Control: no-store\r\nConnection: keep-alive\r\n\r\n";
    if stream.write_all(head.as_bytes()).is_err() {
        return;
    }
    let events = app.job.subscribe();
    let mut hello = app.job.snapshot();
    hello["type"] = json!("hello");
    if write_event(&mut stream, &hello).is_err() {
        return;
    }
    loop {
        let sent = match events.recv_timeout(Duration::from_secs(15)) {
            Ok(event) => write_event(&mut stream, &event),
            // Mantiene viva la conexion.
            Err(mpsc::RecvTimeoutError::Timeout) => stream.write_all(b": ping\n\n").and_then(|_| stream.flush()),
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        if sent.is_err() {
            return; // el navegador se fue; el suscriptor se limpia solo
        }
    }
}

fn write_event(stream: &mut TcpStream, event: &Value) -> std::io::Result<()> {
    stream.write_all(format!("data: {event}\n\n").as_bytes())?;
    stream.flush()
}

/// Nombres de fichero que se pueden pedir: solo el nombre, de un video o una
/// portada. Nada de rutas.
pub fn valid_media_name(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else { return false };
    !stem.is_empty()
        && ["mp4", "mkv", "webm", "jpg"].contains(&ext)
        && name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '.' || c == '-' || c == ' ')
}

/// Igual, pero admite el `carpeta/fichero` con el que la biblioteca nombra los
/// shorts de cada ejecucion.
fn valid_media_id(id: &str) -> bool {
    match id.split_once('/') {
        Some((folder, file)) => {
            !file.contains('/')
                && valid_media_name(file)
                && !folder.is_empty()
                && folder != "."
                && folder != ".."
                && folder.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '-' | ' ' | '(' | ')'))
        }
        None => valid_media_name(id),
    }
}

/// Sirve un short (o su portada) de la carpeta de salida. Con soporte de Range:
/// sin el, el navegador no puede saltar por la barra de tiempo del video.
fn serve_file(app: &Arc<App>, name: &str, request: &Request, stream: &mut TcpStream) {
    if !valid_media_id(name) {
        return respond_error(stream, 400, "nombre invalido");
    }
    // La biblioteca pide `carpeta/fichero` desde la carpeta base; lo de la
    // ejecucion en curso, solo el nombre desde su carpeta.
    let candidates = [app.job.base_dir(), app.job.output_dir()];
    let found = candidates.iter().find_map(|folder| {
        let path = folder.join(name);
        Some((path.canonicalize().ok()?, folder.canonicalize().ok()?))
    });
    let Some((canonical, base)) = found else {
        return respond_error(stream, 404, "no encontrado");
    };
    if !canonical.starts_with(&base) {
        return respond_error(stream, 403, "prohibido");
    }
    stream_file(&canonical, request, stream);
}

/// El podcast preparado para elegir los trozos a mano. La ruta sale del
/// estado del servidor, nunca de la peticion.
fn serve_source(app: &Arc<App>, request: &Request, stream: &mut TcpStream) {
    // En la carpeta de trabajo puede estar ya el podcast de otro trabajo: mejor
    // sin imagen que ensenar un video que no es.
    let path = app.job.source().and_then(|s| {
        let path = PathBuf::from(s["ruta"].as_str()?);
        download::still_the_same(&path, s["origen"].as_str().unwrap_or("")).then_some(path)
    });
    match path {
        Some(path) => stream_file(&path, request, stream),
        None => respond_error(stream, 404, "no hay ningun podcast preparado"),
    }
}

/// Lo que pinta la linea de tiempo del editor (lo mas visto y el volumen).
fn source_info(app: &Arc<App>, stream: &mut TcpStream) {
    let data = app
        .job
        .source()
        .and_then(|s| s["datos"].as_str().map(PathBuf::from))
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    match data {
        Some(data) => respond_json(stream, 200, &data),
        None => respond_error(stream, 404, "no hay ningun podcast preparado"),
    }
}

/// Manda un fichero con soporte de Range: sin el, el navegador no puede
/// saltar por la barra de tiempo del video.
fn stream_file(path: &Path, request: &Request, stream: &mut TcpStream) {
    let Ok(mut file) = std::fs::File::open(path) else { return respond_error(stream, 404, "no encontrado") };
    let size = file.metadata().map_or(0, |m| m.len());
    let name = path.to_string_lossy().to_lowercase();
    let mime = match name.rsplit('.').next().unwrap_or("") {
        "jpg" => "image/jpeg",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        _ => "video/mp4",
    };

    let (mut start, mut end, mut status) = (0u64, size.saturating_sub(1), 200u16);
    if let Some(range) = request.headers.get("range").and_then(|r| r.strip_prefix("bytes=")) {
        let (first, last) = range.split_once('-').unwrap_or((range, ""));
        match (first.trim().parse::<u64>().ok(), last.trim().parse::<u64>().ok()) {
            (Some(a), b) => {
                start = a;
                end = b.map_or(end, |b| b.min(size.saturating_sub(1)));
            }
            (None, Some(n)) => start = size.saturating_sub(n), // los ultimos N bytes
            (None, None) => {}
        }
        if start >= size || start > end {
            return respond(stream, 416, &[("Content-Range", format!("bytes */{size}"))], b"");
        }
        status = 206;
    }

    let length = end - start + 1;
    let mut head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {mime}\r\nAccept-Ranges: bytes\r\nContent-Length: {length}\r\nConnection: close\r\n",
        if status == 206 { "Partial Content" } else { "OK" }
    );
    if status == 206 {
        head.push_str(&format!("Content-Range: bytes {start}-{end}/{size}\r\n"));
    }
    head.push_str("\r\n");
    if stream.write_all(head.as_bytes()).is_err() {
        return;
    }

    use std::io::Seek;
    if file.seek(std::io::SeekFrom::Start(start)).is_err() {
        return;
    }
    let mut remaining = length;
    let mut buffer = vec![0u8; 256 * 1024];
    while remaining > 0 {
        let want = buffer.len().min(remaining as usize);
        match file.read(&mut buffer[..want]) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                if stream.write_all(&buffer[..read]).is_err() {
                    return;
                }
                remaining -= read as u64;
            }
        }
    }
}

fn reveal(app: &Arc<App>, request: &Request, stream: &mut TcpStream) {
    // Con `f` (un id de la biblioteca) se abre la carpeta de ese short.
    let from_id = request
        .query
        .get("f")
        .and_then(|id| library::resolve_short(&app.job.base_dir(), id))
        .and_then(|video| video.parent().map(Path::to_path_buf));
    let folder = from_id.unwrap_or_else(|| app.job.output_dir());
    let _ = std::fs::create_dir_all(&folder);
    let opener = if cfg!(windows) { "explorer" } else if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    match Command::new(opener).arg(&folder).spawn() {
        Ok(_) => respond_json(stream, 200, &json!({"ok": true})),
        Err(error) => respond_json(stream, 200, &json!({"ok": false, "error": error.to_string()})),
    }
}

fn handle_post(app: &Arc<App>, request: &Request, stream: &mut TcpStream) {
    let body: Value = if request.body.is_empty() { json!({}) } else {
        match serde_json::from_slice(&request.body) {
            Ok(body) => body,
            Err(error) => return respond_json(stream, 500, &json!({"ok": false, "error": error.to_string()})),
        }
    };

    let (status, answer) = match request.path.as_str() {
        "/api/run" => run_form(app, body),
        "/api/stop" => {
            if truthy(&body["solo_este"]) {
                app.job.stop_current();
            } else {
                app.job.stop();
            }
            (200, json!({"ok": true}))
        }
        "/api/retry" => match app.job.retry(body["cookies"].as_str().unwrap_or("")) {
            Some(answer) => (200, answer),
            None => (409, json!({"ok": false, "error": "No hay nada que repetir: vuelve a lanzarlo."})),
        },
        "/api/queue/remove" => (200, json!({"ok": app.job.remove_pending(body["n"].as_u64().unwrap_or(0) as usize)})),
        "/api/queue/move" => (200, json!({"ok": app.job.move_pending(body["n"].as_u64().unwrap_or(0) as usize, body["delta"].as_i64().unwrap_or(0))})),
        "/api/short/delete" if short_in_use(app, &body) => (409, json!({"ok": false, "error": IN_USE})),
        "/api/short/delete" => match library::delete_short(&app.job.base_dir(), body["id"].as_str().unwrap_or("")) {
            Ok(removed) => (200, json!({"ok": true, "borrados": removed})),
            Err(error) => (400, json!({"ok": false, "error": error})),
        },
        "/api/channels/follow" => match channels::follow(&app.root, body["url"].as_str().unwrap_or(""), &body["form"], &channels::list_with_ytdlp) {
            Ok(channel) => (200, json!({"ok": true, "channel": channel})),
            Err(error) => (400, json!({"ok": false, "error": error})),
        },
        "/api/channels/unfollow" => match channels::unfollow(&app.root, body["url"].as_str().unwrap_or("")) {
            Ok(()) => (200, json!({"ok": true})),
            Err(error) => (400, json!({"ok": false, "error": error})),
        },
        "/api/channels/check" => (200, json!({"ok": true, "queued": check_channels(app)})),
        "/api/youtube/connect" => {
            let secret = body["secret"].as_str().unwrap_or("").trim().to_string();
            match youtube::connect(&app.root, Path::new(&secret), &|url| open_url(url), &youtube::Endpoints::default()) {
                Ok(channel) => (200, json!({"ok": true, "channel": channel})),
                Err(error) => (400, json!({"ok": false, "error": error.to_string()})),
            }
        }
        "/api/youtube/disconnect" => match youtube::disconnect(&app.root) {
            Ok(()) => (200, json!({"ok": true})),
            Err(error) => (500, json!({"ok": false, "error": error.to_string()})),
        },
        "/api/youtube/upload" => {
            let privacy = body["privacidad"].as_str().unwrap_or("private");
            let publish_at = body["publicar_en"].as_str().filter(|at| !at.is_empty());
            match library::upload_short(&app.job.base_dir(), &app.root, body["id"].as_str().unwrap_or(""), privacy, publish_at, &youtube::Endpoints::default()) {
                Ok(url) => (200, json!({"ok": true, "url": url})),
                Err(error) => (400, json!({"ok": false, "error": error})),
            }
        }
        // Solo direcciones de YouTube y de Google Cloud: la pagina no puede
        // abrir cualquier cosa en el navegador.
        "/api/open" => {
            let url = body["url"].as_str().unwrap_or("");
            let allowed = ["https://youtube.com/", "https://www.youtube.com/", "https://studio.youtube.com/", "https://console.cloud.google.com/"];
            if allowed.iter().any(|prefix| url.starts_with(prefix)) && !url.contains(['"', ' ', '\n']) {
                open_url(url);
                (200, json!({"ok": true}))
            } else {
                (400, json!({"ok": false, "error": "direccion no permitida"}))
            }
        }
        "/api/short/remake" => remake_short(app, &body),
        "/api/short/undo" => {
            if app.job.busy() || short_in_use(app, &body) {
                (409, json!({"ok": false, "error": "Espera a que termine lo que hay en marcha."}))
            } else {
                match library::undo_retouch(&app.job.base_dir(), body["id"].as_str().unwrap_or("")) {
                    Ok(()) => (200, json!({"ok": true})),
                    Err(error) => (400, json!({"ok": false, "error": error})),
                }
            }
        }
        "/api/notify" => match notice_text(&body) {
            Some((title, text)) => {
                ATTENTION_WANTED.store(true, std::sync::atomic::Ordering::SeqCst);
                show_notice(&title, &text);
                (200, json!({"ok": true}))
            }
            None => (400, json!({"ok": false})),
        },
        "/api/focus" => {
            FOCUS_WANTED.store(true, std::sync::atomic::Ordering::SeqCst);
            (200, json!({"ok": true}))
        }
        "/api/preview" => match crate::preview::render_preview(&app.root, &body) {
            Ok(()) => (200, json!({"ok": true})),
            Err(error) => {
                // No es un fallo que ensenar: la pagina se queda con el dibujo.
                log::debug!("Sin vista previa: {error}");
                (200, json!({"ok": false, "error": error}))
            }
        },
        "/api/short/edit" => edit_short(app, &body),
        "/api/short/rename" => match library::rename_short(&app.job.base_dir(), body["id"].as_str().unwrap_or(""), body["titulo"].as_str().unwrap_or("")) {
            Ok(()) => (200, json!({"ok": true})),
            Err(error) => (400, json!({"ok": false, "error": error})),
        },
        "/api/profiles/save" => match library::save_profile(&app.root, body["name"].as_str().unwrap_or(""), &body["data"]) {
            Ok(()) => (200, json!({"ok": true, "profiles": library::load_profiles(&app.root)})),
            Err(error) => (400, json!({"ok": false, "error": error})),
        },
        "/api/profiles/delete" => match library::delete_profile(&app.root, body["name"].as_str().unwrap_or("")) {
            Ok(()) => (200, json!({"ok": true, "profiles": library::load_profiles(&app.root)})),
            Err(error) => (400, json!({"ok": false, "error": error})),
        },
        "/api/queue/clear" => {
            app.job.clear_queue();
            (200, json!({"ok": true}))
        }
        "/api/plan" => (200, plan_state(app)),
        "/api/source/close" => {
            app.job.close_source();
            (200, json!({"ok": true}))
        }
        "/api/plan/save" => save_plan(app, &body),
        "/api/plan/render" => render_plan(app, &body),
        "/api/title" => (200, probe_title(body["url"].as_str().unwrap_or(""), &app.titles)),
        // Para «Probar» en Ajustes: que modelos tiene el servidor local.
        "/api/llm/models" => match body["url"].as_str().map(str::trim).filter(|u| u.starts_with("http://") || u.starts_with("https://")) {
            None => (400, json!({"ok": false, "error": "La dirección tiene que empezar por http://"})),
            Some(url) => match crate::llm::local_models(url) {
                Ok(models) => (200, json!({"ok": true, "models": models})),
                Err(error) => (400, json!({"ok": false, "error": error})),
            },
        },
        "/api/update/check" => {
            app.start_update_check();
            (200, json!({"ok": true}))
        }
        "/api/update/install" => match app.start_update_install() {
            Ok(()) => (200, json!({"ok": true})),
            Err(error) => (400, json!({"ok": false, "error": error})),
        },
        "/api/setup/start" => {
            let tools = if body["gpu"].as_bool().unwrap_or(false) {
                setup::gpu_engine_for_this_pc().map(|tool| vec![tool]).ok_or_else(|| "No hay ninguna tarjeta grafica que se pueda usar.".to_string())
            } else if let Some(size) = body["model"].as_str() {
                match setup::MODELS.iter().find(|(name, _)| *name == size) {
                    Some((name, _)) => Ok(vec![setup::Tool::Model(name)]),
                    None => Err(format!("Modelo desconocido: {size}")),
                }
            } else {
                Ok(setup::missing(&app.root))
            };
            match tools {
                Ok(tools) => {
                    let extra = body["gpu"].as_bool().unwrap_or(false) || body["model"].is_string();
                    // La pantalla del primer arranque puede pedirlo dos veces (al
                    // recargarse): ahi que ya este en marcha es lo que se quiere.
                    if app.start_setup(tools) || !extra {
                        (200, json!({"ok": true}))
                    } else {
                        (409, json!({"ok": false, "error": "Ya se está descargando otra cosa. Espera a que termine y vuelve a intentarlo."}))
                    }
                }
                Err(error) => (400, json!({"ok": false, "error": error})),
            }
        }
        "/api/browse" => browse(app, body["kind"].as_str().unwrap_or("file")),
        _ => return respond_error(stream, 404, "no encontrado"),
    };
    respond_json(stream, status, &answer);
}

fn run_form(app: &Arc<App>, mut form: Value) -> (u16, Value) {
    if !truthy(&form["podcast"]) {
        return (400, json!({"ok": false, "error": "Falta el pódcast: pega su enlace o elige un archivo."}));
    }
    if form.get("moments").is_some_and(|m| !m.is_null()) && moments_arg(&form["moments"]).is_none() {
        return (400, json!({"ok": false, "error": "No has elegido ningún trozo: marca el principio y el final y pulsa «Seleccionar este trozo»."}));
    }
    // El fondo solo hace falta si la composicion lo usa, y para preparar el
    // podcast (elegir a mano) todavia no.
    let layout = form["style"]["layout_mode"].as_str().unwrap_or("stack");
    if !truthy(&form["background"]) && !matches!(layout, "full" | "fit" | "duo" | "stream") && !truthy(&form["prepare"]) {
        return (400, json!({"ok": false, "error": "Falta el vídeo de fondo: pega un enlace o elige un archivo, o cambia la composición a «Solo el pódcast»."}));
    }
    if truthy(&form["review"]) {
        // Revisar antes de montar: se guarda un plan y no se renderiza nada.
        form["plan_out"] = json!(new_plan_path(&app.root).to_string_lossy());
        if form.get("propose").is_none() {
            form["propose"] = json!(0);
        }
    }
    (200, app.job.enqueue(form))
}

/// Mira los canales seguidos y pone en la cola sus episodios nuevos.
/// Devuelve cuantos encolo.
pub fn check_channels(app: &Arc<App>) -> usize {
    let jobs = channels::check(&app.root, &channels::list_with_ytdlp);
    let count = jobs.len();
    for job in jobs {
        run_form(app, job);
    }
    if count > 0 {
        log::info!("Canales seguidos: {count} episodio(s) nuevo(s) en la cola.");
    }
    count
}

/// El texto de un aviso de Windows. La pagina solo dice que ha pasado: el texto
/// sale de aqui.
fn notice_text(body: &Value) -> Option<(String, String)> {
    match body["tipo"].as_str()? {
        "listo" => {
            let (ok, total) = (body["ok"].as_u64()?, body["total"].as_u64()?);
            let title = if ok == 1 { "Tu short está listo".to_string() } else { format!("{ok} shorts listos") };
            let text = if ok == total { "Ya están en Mis shorts.".to_string() } else { format!("Han salido {ok} de {total}. Los que han salido están en Mis shorts.") };
            Some((title, text))
        }
        "elegir" => Some(("El pódcast está preparado".into(), "Ya puedes elegir los trozos en el editor.".into())),
        "error" => Some(("Algo ha fallado".into(), "Abre Viral Shorts para ver qué ha pasado.".into())),
        _ => None,
    }
}

/// La ventana tiene que venir al frente (ver `app`).
static FOCUS_WANTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// La ventana tiene que llamar la atencion en la barra de tareas: funciona aunque
/// las notificaciones de Windows esten apagadas.
static ATTENTION_WANTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn take_attention_request() -> bool {
    ATTENTION_WANTED.swap(false, std::sync::atomic::Ordering::SeqCst)
}

pub fn take_focus_request() -> bool {
    FOCUS_WANTED.swap(false, std::sync::atomic::Ordering::SeqCst)
}

/// Identificador con el que el instalador registra el acceso directo: es lo que
/// hace que el aviso salga con el nombre y el icono de la aplicacion.
const APP_USER_MODEL_ID: &str = "ViralShorts.App";

/// Windows solo ensena avisos de aplicaciones que conoce: esto le dice como se
/// llama esta, tambien si se ha abierto sin pasar por el acceso directo.
fn register_notice_app() {
    #[cfg(windows)]
    {
        let path = format!(r"Software\Classes\AppUserModelId\{APP_USER_MODEL_ID}");
        match winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).create_subkey(path) {
            Ok((key, _)) => {
                let _ = key.set_value("DisplayName", &"Viral Shorts");
            }
            Err(error) => log::debug!("No se pudo registrar el nombre de los avisos: {error}"),
        }
    }
}

/// Un aviso de Windows. Lo pinta PowerShell, que viene con el sistema; los
/// textos van por el entorno para no tener que escaparlos.
fn show_notice(title: &str, text: &str) {
    const SCRIPT: &str = "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] > $null;\
        $x = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02);\
        $t = $x.GetElementsByTagName('text');\
        $null = $t.Item(0).AppendChild($x.CreateTextNode($env:VS_TITLE));\
        $null = $t.Item(1).AppendChild($x.CreateTextNode($env:VS_TEXT));\
        [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($env:VS_APP).Show([Windows.UI.Notifications.ToastNotification]::new($x))";
    register_notice_app();
    let mut command = std::process::Command::new("powershell.exe");
    command
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-ExecutionPolicy", "Bypass", "-Command", SCRIPT])
        .env("VS_TITLE", title)
        .env("VS_TEXT", text)
        .env("VS_APP", APP_USER_MODEL_ID)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // sin ventana de consola
    }
    if let Err(error) = command.spawn() {
        log::debug!("Sin aviso de Windows: {error}");
    }
}

const IN_USE: &str = "Este short se está rehaciendo. Espera a que termine.";

/// El short de la peticion se esta rehaciendo, o esta en la cola para ello.
fn short_in_use(app: &App, body: &Value) -> bool {
    library::resolve_short(&app.job.base_dir(), body["id"].as_str().unwrap_or("")).is_some_and(|video| app.job.is_remaking(&pipeline::retouch_path(&video)))
}

const NOT_RETOUCHABLE: &str = "Este short se montó con una versión anterior y no guarda lo necesario para retocarlo. Los que hagas a partir de ahora sí.";

/// Lo que se puede retocar de un short ya montado: texto, recorte y estilo del
/// plan que se guardo junto a el, y los textos de publicacion actuales.
fn retouch_info(base: &Path, id: &str) -> (u16, Value) {
    let Some(video) = library::resolve_short(base, id) else {
        return (404, json!({"ok": false, "error": "Ese short no existe."}));
    };
    let path = pipeline::retouch_path(&video);
    let clip = match plan::load(&path) {
        Ok(saved) => pipeline::plan_events(&saved).into_iter().next(),
        Err(_) => None,
    };
    let Some(mut clip) = clip else {
        return (409, json!({"ok": false, "error": NOT_RETOUCHABLE}));
    };
    // El titulo puede haberse cambiado en «Mis shorts» despues de montarlo.
    if let Some(data) = std::fs::read_to_string(video.with_extension("json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
        for (from, to) in [("title", "titulo"), ("hook", "gancho"), ("description", "descripcion"), ("hashtags", "hashtags")] {
            if !data["publicacion"][from].is_null() {
                clip[to] = data["publicacion"][from].clone();
            }
        }
    }
    // Para el editor: las palabras con su momento (las de ahora y las de cuando
    // salio, para poder volver a ampliar) y si el podcast sigue en el disco.
    if let Ok(saved) = plan::load(&path) {
        let words = |list: &[crate::words::Word]| list.iter().map(|w| json!([w.text, w.start, w.end])).collect::<Vec<_>>();
        let current = &saved.clips[0];
        let known = current.original.as_ref().map_or((current.start, current.end), |o| (o.start.min(current.start), o.end.max(current.end)));
        clip["detalle"] = json!({
            "palabras": words(&current.words),
            "original": current.original.as_ref().map(|o| words(&o.words)).unwrap_or_default(),
            "transcrito": [known.0, known.1],
            "en_disco": download::still_the_same(Path::new(&saved.podcast.ruta), &saved.podcast.url),
            "quitar_silencios": saved.config["jumpcuts"]["enabled"].as_bool().unwrap_or(true),
        });
    }
    (200, json!({"ok": true, "clip": clip}))
}

/// Abre un short en el editor: prepara su podcast (lo descarga otra vez si se
/// borro) y, cuando esta, el editor se abre en modo retocar.
fn edit_short(app: &Arc<App>, body: &Value) -> (u16, Value) {
    let id = body["id"].as_str().unwrap_or("");
    let Some(video) = library::resolve_short(&app.job.base_dir(), id) else {
        return (404, json!({"ok": false, "error": "Ese short no existe."}));
    };
    let Ok(saved) = plan::load(&pipeline::retouch_path(&video)) else {
        return (409, json!({"ok": false, "error": NOT_RETOUCHABLE}));
    };
    let origin = if download::still_the_same(Path::new(&saved.podcast.ruta), &saved.podcast.url) || saved.podcast.url.is_empty() { saved.podcast.ruta.clone() } else { saved.podcast.url.clone() };
    if origin.is_empty() || (!Path::new(&origin).is_file() && saved.podcast.url.is_empty()) {
        return (409, json!({"ok": false, "error": "El vídeo de este short ya no está en tu ordenador. Vuelve a elegirlo y monta el short de nuevo."}));
    }
    // Con su misma carpeta de salida: si no, la biblioteca dejaria de ver el short.
    let mut form = json!({"podcast": origin, "background": "", "prepare": true, "retoque": id, "output": app.job.base_dir().to_string_lossy()});
    if let Some(cookies) = body["cookies"].as_str().filter(|c| !c.is_empty()) {
        form["style"] = json!({"cookies": cookies});
    }
    (200, app.job.enqueue(form))
}

/// Guarda los cambios en el plan del short y lo pone en la cola para rehacerlo.
fn remake_short(app: &Arc<App>, body: &Value) -> (u16, Value) {
    let base = app.job.base_dir();
    let Some(video) = library::resolve_short(&base, body["id"].as_str().unwrap_or("")) else {
        return (404, json!({"ok": false, "error": "Ese short no existe."}));
    };
    let path = pipeline::retouch_path(&video);
    if !path.is_file() {
        return (409, json!({"ok": false, "error": NOT_RETOUCHABLE}));
    }
    // Dos retoques a la vez del mismo short se pisarian el plan y la copia para deshacer.
    if app.job.is_remaking(&path) {
        return (409, json!({"ok": false, "error": IN_USE}));
    }
    // Antes de tocar nada: asi se puede volver a lo de ahora.
    if let Err(error) = library::backup_short(&video) {
        log::warn!("Sin copia para deshacer el retoque: {error}");
    }
    let mut change = json!({"n": 1});
    for key in ["texto_palabras", "recorte", "rango", "estilo", "publicacion", "restaurar"] {
        if !body[key].is_null() {
            change[key] = body[key].clone();
        }
    }
    if let Err(error) = plan::update(&path, &[change]) {
        return (500, json!({"ok": false, "error": error.to_string()}));
    }
    if let Some(on) = body["quitar_silencios"].as_bool() {
        let setting: Map<String, Value> = std::iter::once(("jumpcuts.enabled".to_string(), json!(on))).collect();
        if let Err(error) = plan::apply_config(&path, &setting) {
            return (500, json!({"ok": false, "error": error.to_string()}));
        }
    }
    let name = video.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mut form = json!({"remake": path.to_string_lossy(), "podcast": name, "output": base.to_string_lossy(), "cookies": body["cookies"].clone()});
    if !body["delete_source"].is_null() {
        form["delete_source"] = body["delete_source"].clone();
    }
    (200, app.job.enqueue(form))
}

fn plan_state(app: &Arc<App>) -> Value {
    match app.job.plan_path().filter(|p| p.is_file()) {
        Some(path) => json!({"ok": true, "plan": {"ruta": path.to_string_lossy(), "clips": plan_clips(&path)}}),
        None => json!({"ok": true, "plan": null}),
    }
}

/// Los candidatos de un plan, tal y como los pinta la interfaz.
fn plan_clips(path: &Path) -> Vec<Value> {
    plan::load(path).map(|p| pipeline::plan_events(&p)).unwrap_or_default()
}

fn plan_target(app: &Arc<App>, body: &Value) -> Option<PathBuf> {
    let path = body["ruta"].as_str().filter(|r| !r.is_empty()).map(PathBuf::from).or_else(|| app.job.plan_path())?;
    path.is_file().then_some(path)
}

fn save_plan(app: &Arc<App>, body: &Value) -> (u16, Value) {
    let Some(path) = plan_target(app, body) else {
        return (400, json!({"ok": false, "error": "no hay ningun plan guardado"}));
    };
    if let Some(changes) = body["clips"].as_array().filter(|c| !c.is_empty()) {
        if let Err(error) = plan::update(&path, changes) {
            return (500, json!({"ok": false, "error": error.to_string()}));
        }
    }
    let overrides: Map<String, Value> = style_pairs(&json!({"style": body["style"]})).into_iter().collect();
    if !overrides.is_empty() {
        if let Err(error) = plan::apply_config(&path, &overrides) {
            return (500, json!({"ok": false, "error": error.to_string()}));
        }
    }
    let clips = plan_clips(&path);
    app.job.set_plan(path, clips.clone());
    (200, json!({"ok": true, "clips": clips}))
}

fn render_plan(app: &Arc<App>, body: &Value) -> (u16, Value) {
    let Some(path) = plan_target(app, body) else {
        return (400, json!({"ok": false, "error": "no hay ningun plan guardado"}));
    };
    let only: Vec<i64> = body["only"].as_array().map(|o| o.iter().filter_map(|n| n.as_f64()).map(|n| n as i64).collect()).unwrap_or_default();
    if only.is_empty() {
        return (400, json!({"ok": false, "error": "no has marcado ningun momento"}));
    }
    let podcast = body["podcast"].as_str().filter(|p| !p.is_empty()).map(str::to_string).unwrap_or_else(|| path.file_name().unwrap_or_default().to_string_lossy().into_owned());
    (
        200,
        app.job.enqueue(json!({
            "from_plan": path.to_string_lossy(),
            "only": only,
            "output": body["output"].as_str().unwrap_or(""),
            "podcast": podcast,
            "clips": only.len(),
            "delete_source": body["delete_source"].clone(),
            "cookies": body["cookies"].clone(),
        })),
    )
}

fn browse(app: &Arc<App>, kind: &str) -> (u16, Value) {
    match &app.picker {
        Some(pick) => (200, json!({"ok": true, "path": pick(kind).unwrap_or_default()})),
        None => (501, json!({"ok": false, "error": "el dialogo de ficheros no esta disponible; pega la ruta a mano."})),
    }
}

// ----------------------------------------------------------------------------
// Arranque
// ----------------------------------------------------------------------------

fn free_listener(preferred: u16) -> std::io::Result<TcpListener> {
    for port in preferred..preferred.saturating_add(20) {
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) {
            return Ok(listener);
        }
    }
    Err(std::io::Error::other(format!("No hay ningun puerto libre entre {preferred} y {}.", preferred.saturating_add(19))))
}

/// Atiende conexiones para siempre, una por hilo. El servidor solo escucha en
/// 127.0.0.1: esto abre procesos en la maquina, no debe salir a la red.
pub fn serve_forever(app: Arc<App>, listener: TcpListener) {
    for stream in listener.incoming().flatten() {
        let app = app.clone();
        std::thread::spawn(move || handle_connection(&app, stream));
    }
}

pub fn open_browser(url: &str) {
    open_url(url);
}

/// Abre una direccion en el navegador del sistema. En Windows sin pasar por
/// cmd: alli & y ^ separan ordenes, y las direcciones de Google van llenas de &.
pub fn open_url(url: &str) {
    let result = if cfg!(windows) {
        ffmpeg::command("rundll32").args(["url.dll,FileProtocolHandler", url]).spawn()
    } else if cfg!(target_os = "macos") {
        Command::new("open").arg(url).spawn()
    } else {
        Command::new("xdg-open").arg(url).spawn()
    };
    if let Err(error) = result {
        log::warn!("No se pudo abrir el navegador ({error}).");
    }
}

/// El servidor ya en marcha (en su propio hilo): la aplicacion, el puerto y la
/// direccion completa, con el token.
pub struct Running {
    pub app: Arc<App>,
    pub port: u16,
    pub url: String,
}

/// Prepara la carpeta de datos y levanta el servidor local en un hilo.
pub fn launch(port: u16) -> Result<Running, String> {
    let root = ffmpeg::project_root();
    ffmpeg::ensure_home(&root, include_str!("../../config.yaml"));
    // Todo lo relativo (config.yaml, work/, output/) se resuelve desde la carpeta
    // de datos, se lance desde donde se lance.
    let _ = std::env::set_current_dir(&root);

    let listener = free_listener(port).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_or(port, |a| a.port());
    let app = App::new(&root, real_spawner());
    let url = format!("http://127.0.0.1:{port}/?t={}", app.token);

    let _ = progress::mode(); // se resuelve aqui, no a mitad de un trabajo
    let serving = app.clone();
    std::thread::spawn(move || serve_forever(serving, listener));
    // Sin prisa: que el arranque y la primera pantalla no esperen a la red.
    let checking = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(3));
        checking.start_update_check();
    });
    // YouTube cambia cada pocas semanas y un yt-dlp viejo deja de descargar: se
    // pone al dia solo, sin esperar a que falle.
    let refreshing = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(8));
        if !refreshing.job.busy() {
            setup::refresh_ytdlp(&refreshing.root, Duration::from_secs(7 * 24 * 3600));
        }
    });
    // Canales seguidos: se miran al poco de abrir y luego cada tres horas.
    let watching = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(90));
        loop {
            check_channels(&watching);
            std::thread::sleep(Duration::from_secs(3 * 3600));
        }
    });
    Ok(Running { app, port, url })
}

/// `viralshorts gui`: la interfaz en el navegador, para quien lo prefiera o no
/// tenga WebView2. No vuelve hasta Ctrl+C.
pub fn run(port: u16, browser: bool) -> i32 {
    let running = match launch(port) {
        Ok(running) => running,
        Err(error) => {
            eprintln!("{error}");
            return 2;
        }
    };
    {
        let job = running.app.job.clone();
        let _ = ctrlc::set_handler(move || {
            job.stop();
            std::process::exit(130);
        });
    }

    println!("{}", "=".repeat(62));
    println!(" viralshorts - interfaz visual");
    println!("{}", "=".repeat(62));
    println!(" Abre esta direccion si no se abre sola:\n   {}", running.url);
    println!(" Ctrl+C para apagar la interfaz.");
    println!("{}", "=".repeat(62));
    let _ = std::io::stdout().flush();
    if browser {
        open_browser(&running.url);
    }

    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

/// Cuanto tarda en pasar a "terminado" un trabajo (para las pruebas).
pub fn wait_for_status(job: &Job, wanted: &str, timeout: Duration) -> bool {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if job.status() == wanted {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    // -- una interfaz con procesos de mentira ------------------------------------------------

    /// Proceso de mentira: suelta unas lineas y espera a que alguien lo libere o lo pare.
    struct Falso {
        lineas: Vec<String>,
        codigo: i32,
        liberar: Receiver<()>,
        parado: Arc<Mutex<bool>>,
        soltar: Sender<()>,
    }

    impl Process for Falso {
        fn read_lines(&mut self, on_line: &mut dyn FnMut(String)) {
            for linea in self.lineas.drain(..) {
                on_line(linea);
            }
            let _ = self.liberar.recv_timeout(Duration::from_secs(5));
        }

        fn wait(&mut self) -> i32 {
            self.codigo
        }

        fn killer(&self) -> Box<dyn Fn() + Send + Sync> {
            let parado = self.parado.clone();
            let soltar = self.soltar.clone();
            Box::new(move || {
                *parado.lock().unwrap() = true;
                let _ = soltar.send(());
            })
        }
    }

    struct Banco {
        job: Arc<Job>,
        lanzados: Arc<Mutex<Vec<Vec<String>>>>,
        liberadores: Arc<Mutex<Vec<Sender<()>>>>,
        parado: Arc<Mutex<bool>>,
    }

    fn banco(lineas: Vec<&str>, codigo: i32, fallar: bool) -> Banco {
        let lanzados: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
        let liberadores: Arc<Mutex<Vec<Sender<()>>>> = Arc::default();
        let parado = Arc::new(Mutex::new(false));
        let (l, lib, par) = (lanzados.clone(), liberadores.clone(), parado.clone());
        let lineas: Vec<String> = lineas.into_iter().map(String::from).collect();
        let spawner: Spawner = Arc::new(move |args, _cwd| {
            if fallar {
                return Err(std::io::Error::other("sin ejecutable"));
            }
            l.lock().unwrap().push(args.to_vec());
            let (soltar, liberar) = mpsc::channel();
            lib.lock().unwrap().push(soltar.clone());
            Ok(Box::new(Falso { lineas: lineas.clone(), codigo, liberar, parado: par.clone(), soltar }) as Box<dyn Process>)
        });
        let dir = tempfile::tempdir().unwrap().keep();
        let job = Job::with_handoff(&dir, spawner, Duration::from_millis(5));
        Banco { job, lanzados, liberadores, parado }
    }

    /// Hasta que el proceso parado ha terminado de verdad.
    fn esperar_libre(job: &Job) {
        let t = Instant::now();
        while job.busy() && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!job.busy());
    }

    fn formulario(n: usize) -> Value {
        json!({"podcast": format!("p{n}"), "background": "b"})
    }

    // -- seguridad ----------------------------------------------------------------------------

    /// Una peticion a mano, con el Host que se quiera.
    fn pedir(port: u16, metodo: &str, ruta: &str, host: &str, token: Option<&str>, cuerpo: &str, extra: &[(&str, &str)]) -> (u16, String, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut texto = format!("{metodo} {ruta} HTTP/1.1\r\nHost: {host}\r\nContent-Length: {}\r\nConnection: close\r\n", cuerpo.len());
        if let Some(t) = token {
            texto.push_str(&format!("X-VS-Token: {t}\r\n"));
        }
        for (k, v) in extra {
            texto.push_str(&format!("{k}: {v}\r\n"));
        }
        texto.push_str("\r\n");
        stream.write_all(texto.as_bytes()).unwrap();
        stream.write_all(cuerpo.as_bytes()).unwrap();
        let mut bruto = Vec::new();
        stream.read_to_end(&mut bruto).unwrap();
        let bruto = String::from_utf8_lossy(&bruto).into_owned();
        let (cabecera, cuerpo) = bruto.split_once("\r\n\r\n").unwrap_or((&bruto, ""));
        let codigo = cabecera.split_whitespace().nth(1).unwrap().parse().unwrap();
        (codigo, cabecera.to_string(), cuerpo.to_string())
    }

    fn servidor(app: &Arc<App>) -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let puerto = listener.local_addr().unwrap().port();
        let app = app.clone();
        std::thread::spawn(move || serve_forever(app, listener));
        puerto
    }

    fn app_de_prueba() -> (Arc<App>, u16, Banco) {
        let b = banco(vec![], 0, false);
        let app = App::with_job(&std::env::temp_dir(), b.job.clone(), "token-de-prueba");
        let puerto = servidor(&app);
        (app, puerto, b)
    }

    #[test]
    fn la_pagina_sin_token_no_se_sirve() {
        let (_app, puerto, _b) = app_de_prueba();
        let (codigo, _, cuerpo) = pedir(puerto, "GET", "/", "127.0.0.1:8760", None, "", &[]);
        assert_eq!(codigo, 403);
        assert!(!cuerpo.contains("token-de-prueba"));
    }

    #[test]
    fn la_pagina_con_token_en_la_url_se_sirve_con_el_token_dentro() {
        let (_app, puerto, _b) = app_de_prueba();
        let (codigo, _, cuerpo) = pedir(puerto, "GET", "/?t=token-de-prueba", "127.0.0.1:8760", None, "", &[]);
        assert_eq!(codigo, 200);
        assert!(cuerpo.contains("token-de-prueba") && !cuerpo.contains("__TOKEN__"));
    }

    #[test]
    fn dns_rebinding_un_dominio_ajeno_no_obtiene_ni_la_pagina() {
        let (_app, puerto, _b) = app_de_prueba();
        let (codigo, _, cuerpo) = pedir(puerto, "GET", "/?t=token-de-prueba", "evil.example:8760", None, "", &[]);
        assert_eq!(codigo, 403);
        assert!(!cuerpo.contains("token-de-prueba"));
    }

    #[test]
    fn los_datos_tambien_piden_token() {
        let (_app, puerto, _b) = app_de_prueba();
        for ruta in ["/api/state", "/api/existing", "/api/video?f=short_1.mp4"] {
            assert_eq!(pedir(puerto, "GET", ruta, "127.0.0.1", None, "", &[]).0, 403, "{ruta}");
        }
        assert_eq!(pedir(puerto, "GET", "/api/existing", "127.0.0.1", Some("token-de-prueba"), "", &[]).0, 200);
        assert_eq!(pedir(puerto, "GET", "/api/existing", "127.0.0.1", Some("token-malo"), "", &[]).0, 403);
        assert_eq!(pedir(puerto, "GET", "/api/existing?t=%C3%B1%C3%B1", "127.0.0.1", None, "", &[]).0, 403, "un token con caracteres raros no rompe el servidor");
    }

    #[test]
    fn post_con_token_pero_host_ajeno_o_sin_token() {
        let (_app, puerto, _b) = app_de_prueba();
        assert_eq!(pedir(puerto, "POST", "/api/stop", "evil.example", Some("token-de-prueba"), "{}", &[]).0, 403);
        assert_eq!(pedir(puerto, "POST", "/api/stop", "127.0.0.1", None, "{}", &[]).0, 403);
        assert_eq!(pedir(puerto, "POST", "/api/stop", "localhost:8760", Some("token-de-prueba"), "{}", &[]).0, 200);
    }

    #[test]
    fn hosts_permitidos() {
        for host in ["127.0.0.1:8760", "localhost:8760", "LOCALHOST", "[::1]:8760"] {
            assert!(host_allowed(host), "{host}");
        }
        for host in ["", "evil.example", "127.0.0.1.evil.example:8760", "localhost.evil.example"] {
            assert!(!host_allowed(host), "{host}");
        }
    }

    #[test]
    fn el_token_es_url_safe_y_distinto_cada_vez() {
        let (a, b) = (new_token(), new_token());
        assert_eq!(a.len(), 22);
        assert_ne!(a, b);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    }

    #[test]
    fn rutas_post_desconocidas_y_cuerpos_rotos() {
        let (_app, puerto, _b) = app_de_prueba();
        assert_eq!(pedir(puerto, "POST", "/api/nada", "127.0.0.1", Some("token-de-prueba"), "{}", &[]).0, 404);
        assert_eq!(pedir(puerto, "POST", "/api/run", "127.0.0.1", Some("token-de-prueba"), "{roto", &[]).0, 500);
        let (codigo, _, cuerpo) = pedir(puerto, "POST", "/api/run", "127.0.0.1", Some("token-de-prueba"), r#"{"podcast": "x"}"#, &[]);
        assert_eq!(codigo, 400);
        assert!(cuerpo.contains("vídeo de fondo") && cuerpo.contains("Solo el pódcast"), "dice que falta y como evitarlo: {cuerpo}");
        // Sin podcast, siempre falta algo.
        let (codigo, _, cuerpo) = pedir(puerto, "POST", "/api/run", "127.0.0.1", Some("token-de-prueba"), r#"{"background": "b"}"#, &[]);
        assert!(codigo == 400 && cuerpo.contains("pódcast"), "{cuerpo}");
        // Con "Solo el podcast" el fondo no hace falta: el trabajo se acepta.
        let (codigo, _, cuerpo) =
            pedir(puerto, "POST", "/api/run", "127.0.0.1", Some("token-de-prueba"), r#"{"podcast": "x", "background": "", "style": {"layout_mode": "full"}}"#, &[]);
        assert_eq!(codigo, 200, "{cuerpo}");
        assert_eq!(pedir(puerto, "POST", "/api/browse", "127.0.0.1", Some("token-de-prueba"), "{}", &[]).0, 501, "sin dialogo, a mano");
    }

    // -- videos -----------------------------------------------------------------------------------

    fn con_videos() -> (Arc<App>, u16, Banco, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("short_1.mp4"), b"0123456789").unwrap();
        std::fs::write(dir.path().parent().unwrap().join("secreto.mp4"), b"no").unwrap();
        let (app, puerto, b) = app_de_prueba();
        app.job.set_output_dir(dir.path().to_path_buf());
        (app, puerto, b, dir)
    }

    fn video(puerto: u16, nombre: &str, extra: &[(&str, &str)]) -> (u16, String, String) {
        pedir(puerto, "GET", &format!("/api/video?f={nombre}&t=token-de-prueba"), "127.0.0.1", None, "", extra)
    }

    #[test]
    fn sirve_el_video_y_los_rangos() {
        let (_app, puerto, _b, _dir) = con_videos();
        let (codigo, _, cuerpo) = video(puerto, "short_1.mp4", &[]);
        assert_eq!((codigo, cuerpo.as_str()), (200, "0123456789"));

        let (codigo, cabecera, cuerpo) = video(puerto, "short_1.mp4", &[("Range", "bytes=2-5")]);
        assert_eq!((codigo, cuerpo.as_str()), (206, "2345"));
        assert!(cabecera.contains("Content-Range: bytes 2-5/10"), "{cabecera}");

        assert_eq!(video(puerto, "short_1.mp4", &[("Range", "bytes=7-")]).2, "789");
        assert_eq!(video(puerto, "short_1.mp4", &[("Range", "bytes=-3")]).2, "789", "los ultimos tres bytes");
        assert_eq!(video(puerto, "short_1.mp4", &[("Range", "bytes=99-")]).0, 416);
    }

    #[test]
    fn no_se_sale_de_la_carpeta() {
        let (_app, puerto, _b, _dir) = con_videos();
        for nombre in ["../secreto.mp4", "..%5Csecreto.mp4", "%2e%2e/secreto.mp4", "C:%5Cwindows%5Cx.mp4", "short_1.txt", ".mp4", "a%00.mp4"] {
            let (codigo, _, cuerpo) = video(puerto, nombre, &[]);
            assert_eq!(codigo, 400, "{nombre}");
            assert_ne!(cuerpo, "no");
        }
        assert_eq!(video(puerto, "short_9.mp4", &[]).0, 404);
    }

    #[test]
    fn nombres_de_medios_validos() {
        for ok in ["short_1.mp4", "short 2.jpg", "a-b.c.webm"] {
            assert!(valid_media_name(ok), "{ok}");
        }
        for mal in ["", ".mp4", "x.exe", "a/b.mp4", "a\\b.mp4", "..", "sin_extension"] {
            assert!(!valid_media_name(mal), "{mal}");
        }
    }

    #[test]
    fn eventos_en_directo_empiezan_con_el_estado() {
        let (_app, puerto, _b) = app_de_prueba();
        let mut stream = TcpStream::connect(("127.0.0.1", puerto)).unwrap();
        stream.write_all(b"GET /api/events?t=token-de-prueba HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        // La cabecera y el primer evento pueden llegar en lecturas distintas.
        let mut texto = String::new();
        let mut bytes = vec![0u8; 8192];
        while !texto.contains("data: {") || !texto.ends_with("\n\n") {
            let leidos = stream.read(&mut bytes).unwrap();
            assert!(leidos > 0, "el servidor cerro la conexion: {texto}");
            texto.push_str(&String::from_utf8_lossy(&bytes[..leidos]));
        }
        assert!(texto.contains("text/event-stream") && texto.contains("data: {"), "{texto}");
        assert!(texto.contains("\"type\":\"hello\"") && texto.contains("\"status\":\"idle\""), "{texto}");
    }

    // -- cola -------------------------------------------------------------------------------------

    #[test]
    fn ejecuciones_simultaneas_arrancan_solo_una() {
        let b = banco(vec![], 0, false);
        let barrera = Arc::new(std::sync::Barrier::new(16));
        let hilos: Vec<_> = (0..16)
            .map(|n| {
                let (job, barrera) = (b.job.clone(), barrera.clone());
                std::thread::spawn(move || {
                    barrera.wait();
                    job.enqueue(formulario(n));
                })
            })
            .collect();
        for hilo in hilos {
            hilo.join().unwrap();
        }
        assert_eq!(b.lanzados.lock().unwrap().len(), 1);
        assert_eq!(b.job.pending_len(), 15);
        b.job.stop();
    }

    #[test]
    fn al_terminar_arranca_el_siguiente_de_la_cola() {
        let b = banco(vec![], 0, false);
        b.job.enqueue(formulario(1));
        let respuesta = b.job.enqueue(formulario(2));
        assert_eq!(respuesta["encolado"], true);
        assert_eq!(respuesta["posicion"], 1);

        b.liberadores.lock().unwrap()[0].send(()).unwrap();
        let t = Instant::now();
        while b.lanzados.lock().unwrap().len() < 2 && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let lanzados = b.lanzados.lock().unwrap().clone();
        assert_eq!(lanzados.len(), 2);
        assert!(lanzados[1].contains(&"p2".to_string()));
        assert_eq!(b.job.pending_len(), 0);
        b.job.stop();
    }

    #[test]
    fn la_cola_se_reordena_y_se_recorta() {
        let b = banco(vec![], 0, false);
        b.job.enqueue(formulario(1));
        for n in 2..=4 {
            b.job.enqueue(formulario(n));
        }
        let orden = |job: &Arc<Job>| -> Vec<String> {
            job.snapshot()["queue"].as_array().unwrap().iter().map(|q| q["podcast"].as_str().unwrap().to_string()).collect()
        };
        assert_eq!(orden(&b.job), ["p2", "p3", "p4"]);
        assert!(b.job.move_pending(3, -1));
        assert_eq!(orden(&b.job), ["p2", "p4", "p3"]);
        assert!(!b.job.move_pending(1, -1), "el primero no puede adelantarse");
        assert!(!b.job.move_pending(3, 1), "el ultimo no puede atrasarse");
        assert!(b.job.move_pending(1, 5), "solo cuenta el sentido");
        assert_eq!(orden(&b.job), ["p4", "p2", "p3"]);
        assert!(b.job.remove_pending(2));
        assert_eq!(orden(&b.job), ["p4", "p3"]);
        assert!(!b.job.remove_pending(0) && !b.job.remove_pending(9));
        b.job.stop();
    }

    #[test]
    fn saltar_el_actual_deja_seguir_a_la_cola() {
        let b = banco(vec![], 0, false);
        b.job.enqueue(formulario(1));
        b.job.enqueue(formulario(2));
        b.job.stop_current();
        let t = Instant::now();
        while b.lanzados.lock().unwrap().len() < 2 && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(b.lanzados.lock().unwrap().len(), 2, "el segundo arranca solo");
        assert_eq!(b.job.pending_len(), 0);
        b.job.stop();
    }

    #[test]
    fn las_cookies_solo_admiten_navegadores_conocidos() {
        let con = |cookies: &str| style_pairs(&json!({"style": {"cookies": cookies}}));
        assert_eq!(con("Firefox"), vec![("download.cookies_from_browser".to_string(), json!("firefox"))]);
        assert!(con("").is_empty() && con("chrome --evil").is_empty() && con("../x").is_empty());
    }

    #[test]
    fn los_ajustes_de_transcripcion_pasan_filtrados() {
        let con = |style: Value| -> std::collections::HashMap<String, Value> { style_pairs(&json!({"style": style})).into_iter().collect() };
        let ok = con(json!({"refine": "large-v3-turbo", "vocab": "Ibai, Auron", "corrections": "spotifai=Spotify
la guapa=La Guapa"}));
        assert_eq!(ok["transcribe.refine_model"], "large-v3-turbo");
        assert_eq!(ok["transcribe.initial_prompt"], "Ibai, Auron");
        assert_eq!(ok["transcribe.corrections"], "spotifai=Spotify;la guapa=La Guapa", "los saltos de linea pasan a ;");
        // Un modelo inventado no llega al pipeline.
        assert!(!con(json!({"refine": "gigante"})).contains_key("transcribe.refine_model"));
        assert!(con(json!({"refine": ""})).is_empty(), "vacio = no se manda y vale lo de config.yaml");
        let largo = con(json!({"vocab": "x".repeat(2000)}));
        assert_eq!(largo["transcribe.initial_prompt"].as_str().unwrap().len(), 600);
    }

    #[test]
    fn los_ajustes_de_aspecto_pasan_filtrados() {
        let con = |style: Value| -> std::collections::HashMap<String, Value> { style_pairs(&json!({"style": style})).into_iter().collect() };
        let ok = con(json!({
            "layout_mode": "Center", "top_ratio": "0.6", "swap": "true", "sub_style": "marker",
            "logo": "C:/marca/logo.png", "logo_pos": "bl", "logo_size": 0.14, "logo_opacity": "0.9", "handle": "@micanal"
        }));
        assert_eq!(ok["layout.mode"], "center");
        assert_eq!(ok["layout.top_ratio"], 0.6);
        assert_eq!(ok["layout.swap"], true);
        assert_eq!(ok["subtitles.style"], "marker");
        assert_eq!(ok["brand.logo"], "C:/marca/logo.png");
        assert_eq!(ok["brand.position"], "bl");
        assert_eq!(ok["brand.scale"], 0.14);
        assert_eq!(ok["brand.handle"], "@micanal");
        // Lo que no es una opcion conocida no llega al pipeline.
        let mal = con(json!({"layout_mode": "diagonal", "sub_style": "arcoiris", "logo_pos": "centro", "swap": "quizas"}));
        assert!(mal.is_empty(), "{mal:?}");
        // Y el pipeline entiende todo lo que manda la interfaz.
        let mut cfg = Config::default();
        for (ajuste, valor) in style_pairs(&json!({"style": {"layout_mode": "full", "swap": true, "sub_style": "neon", "logo_opacity": 0.5, "logo_pos": "br"}})) {
            cfg.set(&format!("{ajuste}={}", value_text(&valor))).unwrap();
        }
        assert_eq!((cfg.layout.mode.as_str(), cfg.layout.swap, cfg.subtitles.style.as_str()), ("full", true, "neon"));
        assert_eq!((cfg.brand.opacity, cfg.brand.position.as_str()), (0.5, "br"));
    }

    /// Codifica para una URL todo lo que no sea alfanumerico.
    fn url_encode(text: &str) -> String {
        text.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
    }

    #[test]
    fn el_formato_cambia_ancho_y_alto_y_el_resto_de_ajustes_se_filtran() {
        let con = |style: Value| -> std::collections::HashMap<String, Value> { style_pairs(&json!({"style": style})).into_iter().collect() };
        let v = con(json!({"format": "4:5"}));
        assert_eq!((v["layout.width"].clone(), v["layout.height"].clone()), (json!(1080), json!(1350)));
        assert_eq!(con(json!({"format": "1:1"}))["layout.height"], 1080);
        assert_eq!(con(json!({"format": "9:16"}))["layout.height"], 1920);
        assert!(con(json!({"format": "16:9"})).is_empty(), "un formato desconocido no cambia nada");
        let otros = con(json!({"sfx": true, "censor_beep": "true", "cover_text": false, "bg_start": "random", "bg_speed": "1.5", "bg_blur": 0.4, "bg_dim": 5, "endcard": true, "endcard_text": "Sigueme"}));
        assert_eq!(otros["audio.sfx"], true);
        assert_eq!(otros["audio.censor_beep"], true);
        assert_eq!(otros["output.cover_text"], false);
        assert_eq!(otros["background.start"], "random");
        assert_eq!(otros["background.speed"], 1.5);
        assert_eq!(otros["background.dim"], 0.6, "se acota a 0.6");
        assert_eq!(otros["end_card.text"], "Sigueme");
        assert!(con(json!({"bg_start": "aleatorio"})).is_empty());
        // El pipeline los entiende todos.
        let mut cfg = Config::default();
        for (ajuste, valor) in style_pairs(&json!({"style": {"format": "4:5", "sfx": true, "bg_start": "random", "bg_speed": 0.75, "endcard": true}})) {
            cfg.set(&format!("{ajuste}={}", value_text(&valor))).unwrap();
        }
        assert_eq!((cfg.layout.height, cfg.audio.sfx, cfg.background.start.as_str(), cfg.background.speed, cfg.end_card.enabled), (1350, true, "random", 0.75, true));
    }

    #[test]
    fn la_imagen_del_logo_se_sirve_solo_si_es_una_imagen() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("logo.png"), b"\x89PNG....").unwrap();
        std::fs::write(dir.path().join("notas.txt"), b"hola").unwrap();
        let (_app, puerto, _b) = app_de_prueba();
        let t = Some("token-de-prueba");
        let pedir_img = |ruta: &str| pedir(puerto, "GET", &format!("/api/image?src={}", url_encode(&dir.path().join(ruta).to_string_lossy())), "127.0.0.1", t, "", &[]);
        assert_eq!(pedir_img("logo.png").0, 200);
        assert_eq!(pedir_img("notas.txt").0, 400, "un .txt no es una imagen");
        assert_eq!(pedir_img("no_esta.png").0, 404);
        assert_eq!(pedir(puerto, "GET", "/api/image?src=x.png", "127.0.0.1", None, "", &[]).0, 403, "sin token no");
    }

    #[test]
    fn biblioteca_borrar_renombrar_y_perfiles_por_http() {
        let dir = tempfile::tempdir().unwrap();
        let (app, puerto, _b) = app_de_prueba();
        app.job.set_base_dir(dir.path().to_path_buf());
        let run = dir.path().join("pod_2026");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(run.join("short_1.mp4"), b"v").unwrap();
        std::fs::write(run.join("short_1.json"), json!({"publicacion": {"title": "a"}}).to_string()).unwrap();
        let t = Some("token-de-prueba");
        let post = |ruta: &str, cuerpo: &str| pedir(puerto, "POST", ruta, "127.0.0.1", t, cuerpo, &[]);

        let (codigo, _, cuerpo) = pedir(puerto, "GET", "/api/existing", "127.0.0.1", t, "", &[]);
        assert_eq!(codigo, 200);
        assert!(cuerpo.contains("pod_2026/short_1.mp4"), "{cuerpo}");
        // El video de una subcarpeta se sirve por su id.
        assert_eq!(pedir(puerto, "GET", "/api/video?f=pod_2026/short_1.mp4", "127.0.0.1", t, "", &[]).0, 200);

        assert_eq!(post("/api/short/rename", r#"{"id": "pod_2026/short_1.mp4", "titulo": "Nuevo"}"#).0, 200);
        assert!(pedir(puerto, "GET", "/api/existing", "127.0.0.1", t, "", &[]).2.contains("Nuevo"));
        assert_eq!(post("/api/short/rename", r#"{"id": "../x/short_1.mp4", "titulo": "Nuevo"}"#).0, 400);

        assert_eq!(post("/api/short/delete", r#"{"id": "pod_2026/short_1.mp4"}"#).0, 200);
        assert!(!run.join("short_1.mp4").exists() && !run.join("short_1.json").exists());
        assert_eq!(post("/api/short/delete", r#"{"id": "pod_2026/short_1.mp4"}"#).0, 400);

        assert_eq!(post("/api/profiles/save", r#"{"name": "Humor", "data": {"clips": 5}}"#).0, 200);
        let (_, _, perfiles) = pedir(puerto, "GET", "/api/profiles", "127.0.0.1", t, "", &[]);
        assert!(perfiles.contains("Humor"), "{perfiles}");
        assert_eq!(post("/api/profiles/save", r#"{"name": "", "data": {}}"#).0, 400);
        assert_eq!(post("/api/profiles/delete", r#"{"name": "Humor"}"#).0, 200);
        assert_eq!(post("/api/profiles/delete", r#"{"name": "Humor"}"#).0, 400);

        // Modelos de voz: la lista existe y un nombre inventado se rechaza.
        let (codigo, _, modelos) = pedir(puerto, "GET", "/api/models", "127.0.0.1", t, "", &[]);
        assert_eq!(codigo, 200);
        assert!(modelos.contains("medium"));
        assert_eq!(post("/api/setup/start", r#"{"model": "gigante"}"#).0, 400);
        // Sin token, nada de esto.
        assert_eq!(pedir(puerto, "POST", "/api/short/delete", "127.0.0.1", None, "{}", &[]).0, 403);
        assert_eq!(pedir(puerto, "GET", "/api/frame?src=C:/x.mp4", "127.0.0.1", None, "", &[]).0, 403);
    }

    #[test]
    fn detener_vacia_la_cola_y_mata_el_proceso() {
        let b = banco(vec![], 0, false);
        b.job.enqueue(formulario(1));
        b.job.enqueue(formulario(2));
        b.job.stop();
        assert!(*b.parado.lock().unwrap());
        assert!(wait_for_status(&b.job, "stopped", Duration::from_secs(5)));
        assert_eq!(b.job.pending_len(), 0);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(b.lanzados.lock().unwrap().len(), 1, "no arranca el siguiente");
        assert_eq!(b.job.status(), "stopped");
    }

    /// Como `Falso`, pero tarda en morir cuando lo paran, como los de verdad.
    struct Lento(Arc<Mutex<(usize, usize)>>, Arc<Mutex<bool>>);

    impl Process for Lento {
        fn read_lines(&mut self, _: &mut dyn FnMut(String)) {
            let t = Instant::now();
            while !*self.1.lock().unwrap() && t.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        fn wait(&mut self) -> i32 {
            self.0.lock().unwrap().0 -= 1;
            1
        }
        fn killer(&self) -> Box<dyn Fn() + Send + Sync> {
            let parar = self.1.clone();
            Box::new(move || *parar.lock().unwrap() = true)
        }
    }

    #[test]
    fn detener_y_volver_a_lanzar_no_deja_dos_a_la_vez() {
        let cuenta: Arc<Mutex<(usize, usize)>> = Arc::default(); // (vivos, maximo)
        let c = cuenta.clone();
        let spawner: Spawner = Arc::new(move |_, _| {
            let mut n = c.lock().unwrap();
            n.0 += 1;
            n.1 = n.1.max(n.0);
            Ok(Box::new(Lento(c.clone(), Arc::default())) as Box<dyn Process>)
        });
        let dir = tempfile::tempdir().unwrap();
        let job = Job::with_handoff(dir.path(), spawner, Duration::from_millis(1));
        job.enqueue(formulario(1));
        job.stop();
        assert_eq!(job.status(), "stopped");
        assert!(job.busy(), "aun se esta muriendo");
        assert_eq!(job.enqueue(formulario(2))["encolado"], true, "espera su turno");
        assert!(wait_for_status(&job, "running", Duration::from_secs(5)));
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(job.status(), "running", "el final del primero no se lleva el estado del segundo");
        assert_eq!(cuenta.lock().unwrap().1, 1, "nunca dos a la vez");
        job.stop();
        esperar_libre(&job);
        assert_eq!(job.status(), "stopped", "el segundo tambien se puede parar");
    }

    #[test]
    fn la_carpeta_de_salida_se_recuerda_al_volver_a_abrir() {
        let b = banco(vec![], 0, false);
        let salida = tempfile::tempdir().unwrap();
        let mut form = formulario(1);
        form["output"] = json!(salida.path().to_string_lossy());
        b.job.enqueue(form);
        b.job.stop();
        let nueva = Job::new(&b.job.root, Arc::new(|_, _| Err(std::io::Error::other("nada"))));
        assert_eq!(nueva.base_dir(), salida.path());
    }

    #[test]
    fn lo_que_falla_se_repite_igual_pero_con_cookies() {
        let b = banco(vec![], 3, false);
        assert!(b.job.retry("firefox").is_none(), "aun no ha fallado nada");
        b.job.enqueue(json!({"remake": "x.json", "podcast": "short_1.mp4"}));
        b.liberadores.lock().unwrap()[0].send(()).unwrap();
        assert!(wait_for_status(&b.job, "error", Duration::from_secs(5)));
        assert_eq!(b.job.retry("firefox").unwrap()["ok"], true);
        let lanzado = b.lanzados.lock().unwrap()[1].clone();
        assert_eq!(lanzado[..2], ["--remake", "x.json"]);
        assert!(lanzado.contains(&"download.cookies_from_browser=firefox".to_string()), "{lanzado:?}");
        b.job.stop();
    }

    #[test]
    fn rehacer_puede_usar_las_cookies_del_navegador() {
        let args = remake_command(&json!({"remake": "x.json", "cookies": "firefox"}));
        assert!(args.contains(&"download.cookies_from_browser=firefox".to_string()), "{args:?}");
        assert_eq!(remake_command(&json!({"remake": "x.json", "cookies": "--exec"})).len(), 2);
    }

    #[test]
    fn si_no_se_puede_lanzar_no_se_queda_en_running() {
        let b = banco(vec![], 0, true);
        b.job.enqueue(formulario(1));
        assert_eq!(b.job.status(), "error");
        let instantanea = b.job.snapshot();
        assert!(instantanea["log"].as_array().unwrap().iter().any(|l| l.as_str().unwrap().contains("No se pudo lanzar")));
    }

    #[test]
    fn un_proceso_que_falla_deja_el_estado_en_error_y_uno_que_acaba_en_done() {
        for (codigo, esperado) in [(0, "done"), (3, "error")] {
            let b = banco(vec![], codigo, false);
            b.job.enqueue(formulario(1));
            b.liberadores.lock().unwrap()[0].send(()).unwrap();
            assert!(wait_for_status(&b.job, esperado, Duration::from_secs(5)), "{esperado}");
        }
    }

    #[test]
    fn los_eventos_del_pipeline_actualizan_el_estado_y_se_reparten() {
        let lineas = vec![
            r#"@@VS {"type":"stage","stage":"transcripcion","label":"Transcribiendo el podcast"}"#,
            r#"@@VS {"type":"clips","clips":[{"n":1}]}"#,
            r#"@@VS {"type":"salida","ruta":"C:/x/podcast_2026"}"#,
            r#"@@VS {"type":"aviso","titulo":"Falta la fuente"}"#,
            r#"@@VS {"type":"clip_done","n":1,"fichero":"short_1.mp4"}"#,
            r#"@@VS {"type":"plan","ruta":"work/plans/p.json","clips":[{"n":1}]}"#,
            "@@VS {roto",
            "una linea de log normal",
            "",
        ];
        let b = banco(lineas, 0, false);
        let eventos = b.job.subscribe();
        b.job.enqueue(formulario(1));
        b.liberadores.lock().unwrap()[0].send(()).unwrap();
        assert!(wait_for_status(&b.job, "done", Duration::from_secs(5)));

        let estado = b.job.snapshot();
        assert_eq!(estado["stage"], "Transcribiendo el podcast");
        assert_eq!(estado["clips"], json!([{"n": 1}]));
        assert_eq!(estado["results"][0]["fichero"], "short_1.mp4");
        assert_eq!(estado["notices"][0]["titulo"], "Falta la fuente");
        assert_eq!(estado["output_dir"].as_str().unwrap().replace('\\', "/"), "C:/x/podcast_2026");
        assert_eq!(estado["plan"]["ruta"], "work/plans/p.json");
        assert!(estado["log"].as_array().unwrap().iter().any(|l| l == "una linea de log normal"));

        let tipos: Vec<String> = eventos.try_iter().map(|e| e["type"].as_str().unwrap_or("").to_string()).collect();
        for esperado in ["job", "stage", "clips", "salida", "aviso", "clip_done", "plan", "log"] {
            assert!(tipos.contains(&esperado.to_string()), "falta {esperado}: {tipos:?}");
        }
    }

    // -- elegir los trozos a mano --------------------------------------------------------------

    #[test]
    fn los_trozos_elegidos_pasan_como_moments_y_los_raros_se_quedan_fuera() {
        assert_eq!(moments_arg(&json!([[12, 40], [130.5, 170.25]])).as_deref(), Some("12.00-40.00,130.50-170.25"));
        assert_eq!(moments_arg(&json!([[40, 12], [5, 5.5], [-3, 10], ["a", 9], [1]])), None, "al reves, cortos, negativos o rotos no");
        assert_eq!(moments_arg(&json!([])), None);
        assert_eq!(moments_arg(&Value::Null), None);
    }

    #[test]
    fn preparar_y_montar_trozos_lanzan_el_pipeline_con_sus_argumentos() {
        use clap::Parser;
        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            args: pipeline::Args,
        }
        let parsea = |form: Value| Cli::try_parse_from(std::iter::once("viralshorts".to_string()).chain(build_command(&form))).unwrap().args;
        let preparar = parsea(json!({"podcast": "p", "background": "", "prepare": true, "plan_out": "x.json"}));
        assert!(preparar.prepare && preparar.plan_out.is_none() && preparar.moments.is_none());
        let montar = parsea(json!({"podcast": "p", "background": "b", "moments": [[1, 31]]}));
        assert_eq!((montar.prepare, montar.moments.as_deref()), (false, Some("1.00-31.00")));
    }

    #[test]
    fn preparar_no_pide_fondo_y_unos_trozos_vacios_se_rechazan() {
        let (app, _puerto, b) = app_de_prueba();
        let (codigo, respuesta) = run_form(&app, json!({"podcast": "p", "background": "", "prepare": true}));
        assert_eq!(codigo, 200, "{respuesta}");
        assert!(b.lanzados.lock().unwrap()[0].contains(&"--prepare".to_string()));
        let (codigo, respuesta) = run_form(&app, json!({"podcast": "p", "background": "b", "moments": []}));
        assert_eq!(codigo, 400);
        assert!(respuesta["error"].as_str().unwrap().contains("trozo"));
        b.job.stop();
    }

    #[test]
    fn el_podcast_preparado_se_sirve_al_editor_y_montar_lo_cierra() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("podcast.mp4");
        std::fs::write(&video, b"0123456789").unwrap();
        let datos = dir.path().join("editor.json");
        std::fs::write(&datos, json!({"duracion": 10.0, "onda": [1, 99], "paso": 0.25, "visto": []}).to_string()).unwrap();
        let (_app, puerto, b) = app_de_prueba();
        let t = Some("token-de-prueba");
        assert_eq!(pedir(puerto, "GET", "/api/source", "127.0.0.1", t, "", &[]).0, 404, "sin preparar no hay nada");

        b.job.handle_event(&json!({"type": "fuente", "ruta": video.to_string_lossy(), "datos": datos.to_string_lossy(), "origen": "p", "duracion": 10.0}).to_string());
        assert_eq!(b.job.snapshot()["fuente"]["origen"], "p");
        let (codigo, cabeceras, cuerpo) = pedir(puerto, "GET", "/api/source?t=token-de-prueba", "127.0.0.1", None, "", &[("Range", "bytes=2-5")]);
        assert_eq!((codigo, cuerpo.as_str()), (206, "2345"));
        assert!(cabeceras.contains("bytes 2-5/10"), "{cabeceras}");
        let (codigo, _, info) = pedir(puerto, "GET", "/api/source/info", "127.0.0.1", t, "", &[]);
        assert_eq!(codigo, 200);
        assert!(info.contains("\"onda\":[1,99]"), "{info}");
        assert_eq!(pedir(puerto, "GET", "/api/source", "127.0.0.1", None, "", &[]).0, 403, "sin token no");

        // Montar los trozos cierra el editor: el podcast deja de ofrecerse.
        b.job.enqueue(json!({"podcast": "p", "background": "b", "moments": [[1, 5]]}));
        assert!(b.job.source().is_none());
        assert_eq!(pedir(puerto, "GET", "/api/source", "127.0.0.1", t, "", &[]).0, 404);
        b.job.stop();
    }

    #[test]
    fn cerrar_el_editor_olvida_el_podcast_y_la_cola_dice_que_es_cada_cosa() {
        let b = banco(vec![], 0, false);
        b.job.handle_event(&json!({"type": "fuente", "ruta": "x.mp4"}).to_string());
        b.job.close_source();
        assert!(b.job.snapshot()["fuente"].is_null());
        b.job.enqueue(json!({"podcast": "p0", "background": "b", "prepare": true}));
        assert_eq!(b.job.snapshot()["elegir"], true, "lo que corre solo prepara");
        b.job.enqueue(json!({"podcast": "p1", "background": "", "prepare": true}));
        b.job.enqueue(json!({"podcast": "p2", "background": "b", "moments": [[1, 5], [9, 20]]}));
        let cola = b.job.snapshot()["queue"].clone();
        assert_eq!((cola[0]["elegir"].clone(), cola[1]["trozos"].clone()), (json!(true), json!(2)));
        b.job.stop();
    }

    // -- retocar un short ya hecho ---------------------------------------------------------------

    fn short_retocable(dir: &Path) -> PathBuf {
        let run = dir.join("pod_2026");
        std::fs::create_dir_all(&run).unwrap();
        let video = run.join("short_2.mp4");
        std::fs::write(&video, b"v").unwrap();
        std::fs::write(run.join("short_2.json"), json!({"publicacion": {"title": "Cambiado a mano", "hook": "OJO"}}).to_string()).unwrap();
        let words = vec![
            crate::words::Word::new("hola", 10.0, 10.4),
            crate::words::Word::new("que", 10.5, 10.7),
            crate::words::Word::new("tal", 10.8, 11.0),
            crate::words::Word::new("estamos", 16.0, 16.5),
        ];
        let clip = crate::scoring::Window::new(10.0, 20.0, words, "hola que tal estamos");
        let fuente = plan::PlanSource { ruta: "C:/w/podcast.mp4".into(), titulo: "Pod".into(), duracion: 600.0, url: "https://youtu.be/x".into() };
        let meta = crate::llm::ClipMetadata { title: "Original".into(), hook: "GANCHO".into(), ..Default::default() };
        plan::save_single(&pipeline::retouch_path(&video), &Config::default(), &fuente, &plan::PlanSource::default(), &clip, Some(&meta), 2, 1).unwrap();
        video
    }

    #[test]
    fn un_short_retocable_dice_lo_que_tiene_y_el_titulo_de_ahora() {
        let dir = tempfile::tempdir().unwrap();
        let video = short_retocable(dir.path());
        let (codigo, info) = retouch_info(dir.path(), "pod_2026/short_2.mp4");
        assert_eq!(codigo, 200, "{info}");
        assert_eq!((info["clip"]["palabras"].clone(), info["clip"]["titulo"].clone()), (json!("hola que tal estamos"), json!("Cambiado a mano")));
        assert_eq!(scan_output(video.parent().unwrap())[0]["retocable"], true);
        // Uno montado con una version anterior no guarda nada que retocar.
        std::fs::remove_file(pipeline::retouch_path(&video)).unwrap();
        assert_eq!(retouch_info(dir.path(), "pod_2026/short_2.mp4").0, 409);
        assert_eq!(scan_output(video.parent().unwrap())[0]["retocable"], false);
        assert_eq!(retouch_info(dir.path(), "../fuera/short_1.mp4").0, 404);
    }

    #[test]
    fn abrir_un_short_en_el_editor_prepara_su_podcast_en_modo_retocar() {
        let dir = tempfile::tempdir().unwrap();
        short_retocable(dir.path());
        let (codigo, info) = retouch_info(dir.path(), "pod_2026/short_2.mp4");
        assert_eq!(codigo, 200);
        assert_eq!(info["clip"]["detalle"]["palabras"][0], json!(["hola", 10.0, 10.4]));
        assert_eq!(info["clip"]["detalle"]["transcrito"], json!([10.0, 20.0]));
        assert_eq!(info["clip"]["detalle"]["en_disco"], false, "C:/w/podcast.mp4 no existe");

        let (app, _puerto, b) = app_de_prueba();
        app.job.set_base_dir(dir.path().to_path_buf());
        let (codigo, respuesta) = edit_short(&app, &json!({"id": "pod_2026/short_2.mp4"}));
        assert_eq!(codigo, 200, "{respuesta}");
        assert_eq!(info["clip"]["detalle"]["quitar_silencios"], true);
        let lanzado = b.lanzados.lock().unwrap()[0].clone();
        assert!(lanzado.contains(&"--prepare".to_string()) && lanzado.contains(&"https://youtu.be/x".to_string()), "se vuelve a bajar del enlace: {lanzado:?}");
        assert_eq!(app.job.base_dir(), dir.path(), "la biblioteca sigue en su carpeta");
        // El podcast preparado lleva el short que se va a retocar.
        b.job.handle_event(&json!({"type": "fuente", "ruta": "x.mp4"}).to_string());
        assert_eq!(b.job.snapshot()["fuente"]["retoque"], "pod_2026/short_2.mp4");
        b.job.stop();
        assert_eq!(edit_short(&app, &json!({"id": "pod_2026/short_7.mp4"})).0, 404);
    }

    #[test]
    fn retocar_guarda_los_cambios_y_pone_el_short_en_la_cola() {
        let dir = tempfile::tempdir().unwrap();
        let video = short_retocable(dir.path());
        let (app, _puerto, b) = app_de_prueba();
        app.job.set_base_dir(dir.path().to_path_buf());
        let (codigo, respuesta) = remake_short(&app, &json!({
            "id": "pod_2026/short_2.mp4", "texto_palabras": "Hola, ¿qué tal estamos?", "estilo": "box",
            "publicacion": {"title": "Nuevo", "hook": "NUEVO"}, "delete_source": false,
        }));
        assert_eq!(codigo, 200, "{respuesta}");
        let lanzado = b.lanzados.lock().unwrap()[0].clone();
        assert_eq!(lanzado[0], "--remake");
        assert!(lanzado[1].ends_with("short_2.retoque.json"));
        assert!(lanzado.contains(&"output.delete_source=off".to_string()));
        let guardado = plan::load(&pipeline::retouch_path(&video)).unwrap();
        let clip = &guardado.clips[0];
        assert_eq!((clip.text.as_str(), clip.style.as_str()), ("Hola, ¿qué tal estamos?", "box"));
        assert_eq!(clip.words[3].start, 16.0, "cada palabra conserva su momento");
        assert_eq!(clip.meta.as_ref().unwrap().title, "Nuevo");
        assert_eq!(guardado.config["jumpcuts"]["enabled"], true, "sin pedirlo no se toca");
        assert_eq!(remake_short(&app, &json!({"id": "pod_2026/short_2.mp4", "estilo": "neon"})).0, 409, "ya se esta rehaciendo");
        assert_eq!(plan::load(&pipeline::retouch_path(&video)).unwrap().clips[0].style, "box", "y no se toca su plan");
        b.job.stop();
        esperar_libre(&b.job);
        remake_short(&app, &json!({"id": "pod_2026/short_2.mp4", "quitar_silencios": false}));
        assert_eq!(plan::load(&pipeline::retouch_path(&video)).unwrap().config["jumpcuts"]["enabled"], false);
        assert_eq!(plan::single_slot(&pipeline::retouch_path(&video)), Some((2, 1)));
        assert_eq!(b.job.snapshot()["status"], "running");
        b.job.stop();
        assert_eq!(remake_short(&app, &json!({"id": "pod_2026/short_9.mp4"})).0, 404);
    }

    #[test]
    fn encajar_no_pide_video_de_fondo_y_los_trozos_pueden_dejar_los_silencios() {
        let (app, _puerto, b) = app_de_prueba();
        let (codigo, respuesta) = run_form(&app, json!({"podcast": "p", "background": "", "style": {"layout_mode": "fit"}}));
        assert_eq!(codigo, 200, "{respuesta}");
        assert!(b.lanzados.lock().unwrap()[0].contains(&"layout.mode=fit".to_string()));
        b.job.stop();
        let args = build_command(&json!({"podcast": "p", "background": "b", "moments": [[1, 31]], "jumpcuts": false}));
        assert!(args.contains(&"--no-jumpcuts".to_string()), "{args:?}");
        let args = build_command(&json!({"podcast": "p", "background": "b", "moments": [[1, 31]], "jumpcuts": true}));
        assert!(!args.contains(&"--no-jumpcuts".to_string()), "{args:?}");
    }

    #[test]
    fn el_texto_de_los_avisos_sale_del_servidor() {
        assert_eq!(notice_text(&json!({"tipo": "listo", "ok": 3, "total": 3})).unwrap().0, "3 shorts listos");
        assert_eq!(notice_text(&json!({"tipo": "listo", "ok": 1, "total": 1})).unwrap().0, "Tu short está listo");
        assert!(notice_text(&json!({"tipo": "listo", "ok": 2, "total": 3})).unwrap().1.contains("2 de 3"));
        assert!(notice_text(&json!({"tipo": "error"})).is_some() && notice_text(&json!({"tipo": "elegir"})).is_some());
        assert!(notice_text(&json!({"tipo": "cualquiera", "texto": "lo que sea"})).is_none(), "la pagina no escribe avisos");
    }

    #[test]
    fn retocar_guarda_la_version_anterior_y_se_puede_deshacer() {
        let dir = tempfile::tempdir().unwrap();
        let video = short_retocable(dir.path());
        let carpeta = video.parent().unwrap().to_path_buf();
        std::fs::write(&video, b"version 1").unwrap();
        std::fs::write(carpeta.join("short_2.txt"), b"texto 1").unwrap();
        std::fs::write(carpeta.join("sin-subtitulos_2.mp4"), b"limpio 1").unwrap();
        std::fs::write(carpeta.join("short_20.mp4"), b"otro short").unwrap();
        let (app, _puerto, b) = app_de_prueba();
        app.job.set_base_dir(dir.path().to_path_buf());
        assert_eq!(scan_output(&carpeta)[0]["deshacer"], false);

        let (codigo, _) = remake_short(&app, &json!({"id": "pod_2026/short_2.mp4", "texto_palabras": "hola que tal, estamos", "estilo": "box"}));
        assert_eq!(codigo, 200);
        b.job.stop();
        // El montaje sustituye el short.
        std::fs::write(&video, b"version 2").unwrap();
        std::fs::write(carpeta.join("short_2.txt"), b"texto 2").unwrap();
        let en_lista: Vec<String> = scan_output(&carpeta).iter().map(|e| e["fichero"].as_str().unwrap().to_string()).collect();
        assert_eq!(en_lista, ["short_2.mp4", "short_20.mp4"], "la copia no sale como otro short");
        assert_eq!(scan_output(&carpeta)[0]["deshacer"], true);

        // Con algo en marcha no se toca: el montaje podria estar escribiendolo.
        while b.job.status() == "running" {
            std::thread::sleep(Duration::from_millis(5));
        }
        library::undo_retouch(dir.path(), "pod_2026/short_2.mp4").unwrap();
        assert_eq!(std::fs::read(&video).unwrap(), b"version 1");
        assert_eq!(std::fs::read(carpeta.join("short_2.txt")).unwrap(), b"texto 1");
        assert_eq!(std::fs::read(carpeta.join("sin-subtitulos_2.mp4")).unwrap(), b"limpio 1");
        assert_eq!(std::fs::read(carpeta.join("short_20.mp4")).unwrap(), b"otro short", "short_20 no es short_2");
        assert_eq!(plan::load(&pipeline::retouch_path(&video)).unwrap().clips[0].style, "", "el plan vuelve con el short");
        assert_eq!(scan_output(&carpeta)[0]["deshacer"], false);
        assert!(library::undo_retouch(dir.path(), "pod_2026/short_2.mp4").is_err(), "deshacer es una vez");
        assert!(!std::fs::read_dir(&carpeta).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("anterior_")));
    }

    #[test]
    fn borrar_un_short_se_lleva_tambien_su_version_anterior() {
        let dir = tempfile::tempdir().unwrap();
        let video = short_retocable(dir.path());
        library::backup_short(&video).unwrap();
        assert!(library::has_backup(&video));
        library::delete_short(dir.path(), "pod_2026/short_2.mp4").unwrap();
        let quedan = std::fs::read_dir(video.parent().unwrap()).unwrap().count();
        assert_eq!(quedan, 0);
    }

    #[test]
    fn se_pueden_quitar_los_subtitulos_y_el_gancho() {
        let pares: Map<String, Value> = style_pairs(&json!({"style": {"subs": "false", "hook": false}})).into_iter().collect();
        assert_eq!((pares["subtitles.enabled"].clone(), pares["hook.enabled"].clone()), (json!(false), json!(false)));
        let mut cfg = Config::default();
        for (ajuste, valor) in pares {
            cfg.set(&format!("{ajuste}={}", value_text(&valor))).unwrap();
        }
        assert!(!cfg.subtitles.enabled && !cfg.hook.enabled);
    }

    #[test]
    fn un_formulario_de_plan_lanza_from_plan() {
        let b = banco(vec![], 0, false);
        b.job.enqueue(json!({"from_plan": "work/plans/p.json", "only": [1, 4], "output": "salida", "podcast": "p"}));
        let lanzado = b.lanzados.lock().unwrap()[0].clone();
        assert_eq!(lanzado, ["--from-plan", "work/plans/p.json", "--only", "1,4", "--output", "salida"]);
        b.job.stop();
    }

    #[test]
    fn un_cliente_desconectado_se_olvida_sin_romper_nada() {
        let b = banco(vec![], 0, false);
        drop(b.job.subscribe());
        b.job.publish(json!({"type": "log"}));
        assert_eq!(b.job.subscribers.lock().unwrap().len(), 0);
    }

    // -- carpeta de salida -------------------------------------------------------------------------

    #[test]
    fn elige_la_ejecucion_mas_reciente_con_shorts() {
        let dir = tempfile::tempdir().unwrap();
        let (vieja, nueva, vacia) = (dir.path().join("a_1"), dir.path().join("b_2"), dir.path().join("c_3"));
        for carpeta in [&vieja, &nueva, &vacia] {
            std::fs::create_dir(carpeta).unwrap();
        }
        std::fs::write(vieja.join("short_1.mp4"), b"x").unwrap();
        std::thread::sleep(Duration::from_millis(50));
        std::fs::write(nueva.join("short_1.mp4"), b"x").unwrap();
        // El tiempo de modificacion de la carpeta cambia al escribir dentro.
        assert_eq!(latest_run_dir(dir.path()), nueva);
    }

    #[test]
    fn sin_subcarpetas_se_queda_con_la_base() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(latest_run_dir(dir.path()), dir.path());
        std::fs::write(dir.path().join("short_1.mp4"), b"x").unwrap();
        assert_eq!(latest_run_dir(dir.path()), dir.path());
        assert_eq!(latest_run_dir(Path::new("no/existe")), Path::new("no/existe"));
    }

    #[test]
    fn los_shorts_ya_generados_con_sus_textos() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("short_1.mp4"), b"x").unwrap();
        std::fs::write(dir.path().join("short_2.mp4"), b"x").unwrap();
        std::fs::write(
            dir.path().join("short_1.json"),
            json!({"fuente": {"marca": "9:23"}, "publicacion": {"title": "T", "hook": "G", "description": "Desc.", "hashtags": ["a", "b"]}}).to_string(),
        )
        .unwrap();
        let hallados = scan_output(dir.path());
        assert_eq!(hallados.len(), 2);
        assert_eq!((hallados[0]["titulo"].clone(), hallados[0]["pie"].clone(), hallados[0]["marca"].clone()), (json!("T"), json!("Desc.\n\n#a #b"), json!("9:23")));
        assert_eq!(hallados[1]["titulo"], "", "un short sin json sale igualmente");
        assert!(scan_output(Path::new("no/existe")).is_empty());
    }

    // -- linea de comandos -----------------------------------------------------------------------------

    fn comando(extra: Value) -> Vec<String> {
        let mut form = json!({"podcast": "https://youtu.be/abc", "background": "juego.mp4"});
        form.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        build_command(&form)
    }

    fn pares(args: &[String]) -> Vec<String> {
        args.iter().enumerate().filter(|(_, a)| *a == "--set").map(|(i, _)| args[i + 1].clone()).collect()
    }

    fn tras<'a>(args: &'a [String], bandera: &str) -> &'a str {
        &args[args.iter().position(|a| a == bandera).unwrap() + 1]
    }

    #[test]
    fn lo_minimo() {
        let args = comando(json!({}));
        assert_eq!(args, ["--podcast", "https://youtu.be/abc", "--background", "juego.mp4"]);
    }

    #[test]
    fn borrar_el_video_al_terminar_solo_se_menciona_si_se_apaga() {
        assert!(pares(&comando(json!({"delete_source": true}))).is_empty());
        assert_eq!(pares(&comando(json!({"delete_source": false}))), ["output.delete_source=off"]);
        let montar = plan_command(&json!({"from_plan": "p.json", "only": [2], "delete_source": false}));
        assert_eq!(pares(&montar), ["output.delete_source=off"]);
        assert!(pares(&plan_command(&json!({"from_plan": "p.json", "delete_source": null}))).is_empty());
    }

    #[test]
    fn los_interruptores_apagados_pasan_su_bandera() {
        let args = comando(json!({"llm": false, "reframe": false, "censor": false, "prescan": false, "zoom": true}));
        for bandera in ["--no-llm", "--no-reframe", "--no-censor", "--full-transcript"] {
            assert!(args.contains(&bandera.to_string()), "{bandera}");
        }
        assert!(!args.contains(&"--no-zoom".to_string()));
    }

    #[test]
    fn los_numeros_llegan_como_numeros() {
        let args = comando(json!({"clips": "5", "min_duration": "20", "head_skip": 0, "beam": 1, "regions": "9.0"}));
        assert_eq!(tras(&args, "--clips"), "5");
        assert_eq!(tras(&args, "--min-duration"), "20.0");
        assert_eq!(tras(&args, "--head-skip"), "0.0");
        assert_eq!(tras(&args, "--beam"), "1");
        assert_eq!(tras(&args, "--regions"), "9");
    }

    #[test]
    fn estilo_valido() {
        let args = comando(json!({"style": {"font_size": "80", "color_active": "#ffcc00", "position": 1.7, "words": 3, "encoder": " off "}}));
        let p = pares(&args);
        for esperado in ["subtitles.font_size=80", "subtitles.color_active=#FFCC00", "subtitles.vertical_position_ratio=1.0", "subtitles.max_words_per_group=3", "output.hardware_encoder=off"] {
            assert!(p.contains(&esperado.to_string()), "{esperado} en {p:?}");
        }
    }

    #[test]
    fn estilo_invalido_se_ignora_y_el_navegador_no_elige_el_ajuste() {
        let args = comando(json!({"style": {"color_active": "rojo", "font_size": "mucho", "ajuste_inventado": "x", "font_name": "", "llm.model": "otro", "output.dir": "/"}}));
        assert!(pares(&args).is_empty(), "{:?}", pares(&args));
    }

    #[test]
    fn los_ajustes_de_estilo_valen_para_el_programa() {
        // Todo lo que la interfaz puede mandar tiene que entenderlo `--set`.
        let mut cfg = Config::default();
        let estilo = json!({"style": {"font_name": "Impact", "font_size": 70, "color_active": "#00FF00", "position": 0.25, "words": 2, "hook_size": 50, "max_height": 720, "workers": 2, "encoder": "off"}});
        for (ajuste, valor) in style_pairs(&estilo) {
            cfg.set(&format!("{ajuste}={}", value_text(&valor))).unwrap_or_else(|e| panic!("{ajuste}: {e}"));
        }
        assert_eq!((cfg.subtitles.font_size, cfg.subtitles.font_name.as_str(), cfg.download.max_height, cfg.output.render_workers), (70, "Impact", 720, 2));
        assert_eq!(cfg.subtitles.vertical_position_ratio, 0.25);
    }

    #[test]
    fn plan_en_dos_tiempos() {
        let args = comando(json!({"plan_out": "work/plans/p.json", "propose": 9, "dry_run": true}));
        assert_eq!(tras(&args, "--plan-out"), "work/plans/p.json");
        assert_eq!(tras(&args, "--propose"), "9");
        assert!(!args.contains(&"--dry-run".to_string()));
        assert!(comando(json!({"dry_run": true})).contains(&"--dry-run".to_string()));
    }

    #[test]
    fn los_argumentos_que_manda_la_interfaz_los_entiende_el_pipeline() {
        use clap::Parser;
        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            args: pipeline::Args,
        }
        let form = json!({"podcast": "p", "background": "b", "clips": 3, "min_duration": 25, "max_duration": 45, "head_skip": 60, "tail_skip": 30,
            "output": "salida", "model": "small", "language": "es", "beam": 1, "regions": 12, "llm": false, "reframe": false, "zoom": false,
            "jumpcuts": false, "prescan": false, "title_card": false, "context": false, "censor": false, "plan_out": "p.json", "propose": 9,
            "style": {"font_size": 80, "color_active": "#FFF200", "position": 0.3, "words": 3, "hook_size": 60, "max_height": 720, "workers": 0, "encoder": "auto"}});
        let args = build_command(&form);
        let analizado = Cli::try_parse_from(std::iter::once("viralshorts".to_string()).chain(args)).unwrap().args;
        assert_eq!((analizado.clips, analizado.regions, analizado.propose), (Some(3), Some(12), Some(9)));
        assert!(analizado.no_llm && analizado.no_censor && analizado.full_transcript && analizado.plan_out.is_some());
        let mut cfg = Config::default();
        pipeline::apply_overrides(&mut cfg, &analizado).unwrap();
        assert_eq!(cfg.subtitles.font_size, 80);
    }

    // -- ficheros y plan -----------------------------------------------------------------------------------

    #[test]
    fn el_titulo_de_un_fichero_local_sale_del_nombre_y_se_recuerda() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("Mi Podcast.mp4");
        std::fs::write(&video, b"x").unwrap();
        let cache = Mutex::new(HashMap::new());
        let respuesta = probe_title(video.to_str().unwrap(), &cache);
        assert_eq!((respuesta["ok"].clone(), respuesta["title"].clone(), respuesta["source"].clone()), (json!(true), json!("Mi Podcast"), json!("archivo")));
        assert_eq!(cache.lock().unwrap().len(), 1);
        assert_eq!(probe_title("   ", &cache)["ok"], false);
    }

    #[test]
    fn guardar_y_montar_un_plan_desde_la_interfaz() {
        let b = banco(vec![], 0, false);
        let dir = tempfile::tempdir().unwrap();
        let app = App::with_job(dir.path(), b.job.clone(), "t");
        let ruta = dir.path().join("plan.json");
        let fuente = plan::PlanSource { ruta: "p.mp4".into(), titulo: "P".into(), duracion: 10.0, url: String::new() };
        let clips: Vec<crate::scoring::Window> = (0..2).map(|i| crate::scoring::Window::new(i as f64 * 100.0, i as f64 * 100.0 + 30.0, vec![], "texto")).collect();
        plan::save(&ruta, &Config::default(), &fuente, &fuente, &[], &clips, &HashMap::new(), 2).unwrap();

        let (codigo, respuesta) = save_plan(&app, &json!({"ruta": ruta.to_string_lossy(), "clips": [{"n": 1, "seleccionado": false}], "style": {"font_size": 99}}));
        assert_eq!(codigo, 200);
        assert_eq!(respuesta["clips"][0]["seleccionado"], false);
        assert_eq!(plan::load(&ruta).unwrap().config["subtitles"]["font_size"], 99);
        assert_eq!(b.job.plan_path(), Some(ruta.clone()));

        assert_eq!(render_plan(&app, &json!({"ruta": ruta.to_string_lossy(), "only": []})).0, 400);
        let (codigo, respuesta) = render_plan(&app, &json!({"ruta": ruta.to_string_lossy(), "only": [2]}));
        assert_eq!((codigo, respuesta["encolado"].clone()), (200, json!(false)));
        assert_eq!(b.lanzados.lock().unwrap()[0][..4], ["--from-plan", ruta.to_string_lossy().as_ref(), "--only", "2"]);
        b.job.stop();

        assert_eq!(save_plan(&app, &json!({"ruta": "no/existe.json"})).0, 400);
        let sin_plan = App::with_job(dir.path(), banco(vec![], 0, false).job, "t");
        assert_eq!(plan_state(&sin_plan)["plan"], Value::Null);
    }

    #[test]
    fn el_estado_de_las_actualizaciones_pide_token_y_cuenta_la_version() {
        let (_app, puerto, _b) = app_de_prueba();
        assert_eq!(pedir(puerto, "GET", "/api/update", "127.0.0.1", None, "", &[]).0, 403);
        let (codigo, _, cuerpo) = pedir(puerto, "GET", "/api/update", "127.0.0.1", Some("token-de-prueba"), "", &[]);
        let datos: Value = serde_json::from_str(&cuerpo).unwrap();
        assert_eq!((codigo, datos["current"].clone(), datos["available"].clone()), (200, json!(update::CURRENT), Value::Null));
        assert_eq!(pedir(puerto, "POST", "/api/update/check", "evil.example", Some("token-de-prueba"), "{}", &[]).0, 403);
    }

    #[test]
    fn no_se_actualiza_con_un_trabajo_en_marcha() {
        let b = banco(vec![], 0, false);
        let app = App::with_job(&std::env::temp_dir(), b.job.clone(), "t");
        b.job.enqueue(formulario(1));
        let error = app.start_update_install().unwrap_err();
        assert!(error.contains("trabajo en marcha"), "{error}");
        b.job.stop();
        esperar_libre(&b.job);
        assert!(app.start_update_install().is_ok(), "sin trabajo en marcha si se puede");
    }

    #[test]
    fn los_ajustes_nuevos_llegan_al_pipeline_y_se_filtran() {
        let pares: Map<String, Value> = style_pairs(&json!({"style": {
            "layout_mode": "stream", "hook_pos": "middle", "hook_color": "#ff00aa", "hook_time": "20",
            "trim_burned": "false", "llm_provider": "local", "llm_url": "http://localhost:1234/v1", "llm_model": "qwen2.5:7b",
        }}))
        .into_iter()
        .collect();
        assert_eq!(pares["layout.mode"], "stream");
        assert_eq!(pares["hook.position"], "middle");
        assert_eq!(pares["hook.color"], "#FF00AA");
        assert_eq!(pares["hook.duration"], json!(8.0), "se acota");
        assert_eq!(pares["subtitles.trim_burned"], json!(false));
        assert_eq!((pares["llm.provider"].clone(), pares["llm.local_url"].clone()), (json!("local"), json!("http://localhost:1234/v1")));
        assert_eq!(pares["llm.local_model"], "qwen2.5:7b");
        let malos: Map<String, Value> = style_pairs(&json!({"style": {"hook_pos": "fuera", "llm_provider": "openai"}})).into_iter().collect();
        assert!(malos.is_empty(), "{malos:?}");
    }

    #[test]
    fn la_pagina_embebida_es_la_de_siempre() {
        assert!(INDEX_HTML.contains("const TOKEN = \"__TOKEN__\""));
        assert!(INDEX_HTML.contains("X-VS-Token") && INDEX_HTML.contains("/api/events"));
    }
}
