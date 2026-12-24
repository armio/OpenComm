//! Every text of the interface, in English and Spanish.

use super::theme::Look;
use chrono::{DateTime, Local, Utc};
use gpui::App;
use opencomm_core::{
    api::{ErrorCode, ModelInfo},
    config::{TimeFormat, UiLanguage},
    model::SystemMarker,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    En,
    Es,
}

impl Lang {
    pub fn resolve(setting: UiLanguage) -> Self {
        match setting {
            UiLanguage::En => Self::En,
            UiLanguage::Es => Self::Es,
            UiLanguage::Auto => {
                Self::from_locale(sys_locale::get_locale().as_deref().unwrap_or_default())
            }
        }
    }

    fn from_locale(locale: &str) -> Self {
        let language = locale.split(['-', '_', '.']).next().unwrap_or_default();
        if language.eq_ignore_ascii_case("es") {
            Self::Es
        } else {
            Self::En
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Es => "es",
        }
    }

    pub fn strings(self) -> &'static Strings {
        match self {
            Self::En => &EN,
            Self::Es => &ES,
        }
    }
}

/// The texts in the current language.
pub fn t(cx: &App) -> &'static Strings {
    Look::get(cx).lang.strings()
}

/// Replaces each `{}` in turn.
pub fn fill(template: &str, values: &[&str]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut values = values.iter();
    let mut parts = template.split("{}");
    out.push_str(parts.next().unwrap_or_default());
    for part in parts {
        out.push_str(values.next().unwrap_or(&""));
        out.push_str(part);
    }
    out
}

macro_rules! strings {
    ($($name:ident: $en:literal, $es:literal;)*) => {
        pub struct Strings { $(pub $name: &'static str,)* }
        static EN: Strings = Strings { $($name: $en,)* };
        static ES: Strings = Strings { $($name: $es,)* };
        #[cfg(test)]
        const PAIRS: &[(&str, &str, &str)] = &[$((stringify!($name), $en, $es),)*];
    };
}

strings! {
    // Capture
    start: "Start", "Iniciar";
    stop: "Stop", "Detener";
    stop_confirm: "Yes, stop", "Sí, detener";
    state_stopped: "Stopped", "Detenido";
    state_starting: "Opening the input", "Abriendo la entrada";
    state_running: "Listening", "Escuchando";
    state_reconnecting: "Reconnecting", "Reconectando";
    no_input_device: "No input chosen", "Sin entrada elegida";
    device_format: "{} · {} ch", "{} · {} can.";

    // Top bar
    mute_alerts: "Mute alerts", "Silenciar";
    alerts_muted: "Muted", "En silencio";
    text_smaller: "Smaller text", "Texto más pequeño";
    text_bigger: "Bigger text", "Texto más grande";
    overlay: "Overlay", "Flotante";
    settings: "Settings", "Ajustes";
    done: "Done", "Listo";
    back: "Back", "Atrás";

    // Channel strip
    no_channels: "No channels yet", "Aún no hay canales";
    add_channels: "Add channels", "Añadir canales";
    channel_off: "Off", "Apagado";
    channel_missing: "Not on this input", "No está en esta entrada";
    channel_n: "Channel {}", "Canal {}";

    // Log
    speaking: "Speaking", "Hablando";
    transcribing: "Transcribing", "Transcribiendo";
    jump_latest: "Jump to latest", "Ir a lo último";
    jump_unread: "Jump to latest · {} new", "Ir a lo último · {} sin leer";
    jump_keyword: "Keyword · {} new", "Palabra clave · {} sin leer";
    copy: "Copy", "Copiar";
    copied: "Copied", "Copiado";
    flag: "Flag", "Marcar";
    unflag: "Remove flag", "Quitar marca";
    close: "Close", "Cerrar";
    only_channel: "Only {}", "Solo {}";
    show_all: "Show all channels", "Ver todos los canales";
    hidden_messages: "{} new on other channels", "{} sin leer en otros canales";
    empty_running: "Listening. Messages will appear here.", "Escuchando. Los mensajes aparecerán aquí.";
    empty_stopped: "Ready. Press Start to listen.", "Todo listo. Pulsa Iniciar para escuchar.";
    lang_mixed: "ES+EN", "ES+EN";
    unclear: "Unclear", "Dudoso";

    // Markers
    marker_started: "Capture started", "Captura iniciada";
    marker_stopped: "Capture stopped", "Captura detenida";
    marker_device_lost: "Input lost", "Entrada perdida";
    marker_device_recovered: "Input is back after {} s", "La entrada volvió tras {} s";
    marker_format: "The input format changed", "Cambió el formato de la entrada";
    marker_missed: "Audio missed: {} s", "Audio perdido: {} s";
    marker_failed: "Speech could not be transcribed", "No se pudo transcribir lo que se dijo";

    // Problem states
    setup_input_title: "Choose the input", "Elige la entrada";
    setup_input_body: "Pick the audio interface or Dante Virtual Soundcard that carries your comms.", "Elige la interfaz de audio o la Dante Virtual Soundcard por donde llega el intercom.";
    setup_input_action: "Choose input", "Elegir entrada";
    setup_channels_title: "Choose the channels", "Elige los canales";
    setup_channels_body: "Add the inputs to transcribe. Each one is a sender in the log.", "Añade las entradas que quieres transcribir. Cada una es un remitente en el registro.";
    model_missing_title: "Download the speech model", "Descarga el modelo de voz";
    model_missing_body: "{}, {}. It runs on this computer; audio never leaves it.", "{}, {}. Funciona en este equipo; el audio nunca sale de él.";
    model_downloading_title: "Downloading the speech model", "Descargando el modelo de voz";
    model_loading_title: "Loading the speech model", "Cargando el modelo de voz";
    model_loading_body: "Speech heard now is transcribed when the model is ready.", "Lo que se diga ahora se transcribirá cuando el modelo esté listo.";
    model_failed_title: "The speech model does not work", "El modelo de voz no funciona";
    try_again: "Try again", "Reintentar";
    choose_model: "Choose a model", "Elegir modelo";
    mic_denied_title: "macOS blocks the audio input", "macOS bloquea la entrada de audio";
    mic_denied_body: "Open System Settings, Privacy & Security, Microphone, and switch OpenComm on. Dante inputs need this too.", "Abre Ajustes del Sistema, Privacidad y seguridad, Micrófono, y activa OpenComm. Las entradas Dante también lo necesitan.";
    mic_restricted_body: "A policy on this Mac blocks the microphone. Ask its administrator.", "Una política de este Mac bloquea el micrófono. Consulta a su administrador.";
    open_system_settings: "Open System Settings", "Abrir Ajustes del Sistema";
    device_lost_title: "{} is not available", "{} no está disponible";
    device_lost_body: "Reconnecting by itself. OpenComm never switches to another input.", "Se reconecta sola. OpenComm nunca cambia a otra entrada.";
    the_input: "The input", "La entrada";
    config_invalid_title: "config.toml has an error", "config.toml tiene un error";
    config_invalid_line: "Line {}: {}", "Línea {}: {}";
    config_invalid_more: "And {} more.", "Y {} más.";
    config_invalid_body: "The last valid settings stay active.", "Siguen activos los últimos ajustes válidos.";
    open_config_folder: "Open the folder", "Abrir la carpeta";

    // Models
    download_size: "Download {}", "Descargar {}";
    cancel: "Cancel", "Cancelar";
    use_model: "Use", "Usar";
    in_use: "In use", "En uso";
    recommended: "Recommended for this computer", "Recomendado para este equipo";
    recommended_is: "Recommended for this computer: {}.", "Recomendado para este equipo: {}.";
    other_models: "Other models", "Otros modelos";
    model_not_downloaded: "Not downloaded", "Sin descargar";
    model_partial: "{}% downloaded", "{} % descargado";
    model_downloading: "Downloading {}%", "Descargando {} %";
    model_downloaded: "Downloaded", "Descargado";
    model_loading: "Loading", "Cargando";
    model_ready: "Ready", "Listo";
    model_failed: "Failed", "Falló";
    model_memory: "{} on disk · {} memory · {}", "{} en disco · {} de memoria · {}";

    // Status line
    status_model: "Model: {}", "Modelo: {}";
    status_queue: "Queue {}", "Cola {}";
    status_latency: "Delay {} s", "Retraso {} s";
    status_agents_off: "Agents off", "Agentes: no";
    status_agents_on: "Agents: full access", "Agentes: acceso total";
    status_agents_read: "Agents: read only", "Agentes: solo lectura";
    status_agents_busy: "Agents: port busy", "Agentes: puerto ocupado";
    status_agents_error: "Agents: error", "Agentes: error";

    // Tabs
    tab_input: "Input", "Entrada";
    tab_transcription: "Speech", "Voz";
    tab_alerts: "Alerts", "Avisos";
    tab_display: "Display", "Pantalla";
    tab_agents: "Agents", "Agentes";
    tab_session: "Session", "Sesión";

    // Input tab
    input_device: "Input device", "Dispositivo de entrada";
    refresh: "Refresh", "Actualizar";
    no_devices: "No audio inputs found. Connect the interface or start Dante Virtual Soundcard, then refresh.", "No hay entradas de audio. Conecta la interfaz o inicia Dante Virtual Soundcard y actualiza.";
    device_missing: "Not connected", "No conectado";
    device_details: "{} channels · {}", "{} canales · {}";
    device_details_one: "{} channel · {}", "{} canal · {}";
    switch_device_confirm: "Tap again to switch. About a second is missed.", "Toca otra vez para cambiar. Se pierde un segundo.";
    auto_start: "Start listening when the app opens", "Escuchar al abrir la app";
    channels: "Channels", "Canales";
    listen: "Listen", "Escuchar";
    edit: "Edit", "Editar";
    add_channel: "Add a channel", "Añadir un canal";
    add_channel_help: "Tap an input number. The bar shows its level.", "Toca un número de entrada. La barra muestra su nivel.";
    add_channel_no_device: "Choose a connected input device first.", "Elige primero un dispositivo conectado.";

    // Channel sheet
    listen_help: "Transcribe this channel", "Transcribir este canal";
    channel_alerts: "Alerts", "Avisos";
    channel_alerts_help: "Raise alerts for its messages", "Avisar de sus mensajes";
    only_this: "Show only this channel", "Ver solo este canal";
    only_this_help: "Hides the others in the log. They are still transcribed.", "Oculta los demás en el registro. Se siguen transcribiendo.";
    name: "Name", "Nombre";
    save: "Save", "Guardar";
    color: "Color", "Color";
    color_n: "Color {}", "Color {}";
    gate: "Noise gate", "Puerta de ruido";
    gate_help: "Ignores everything quieter than this level. Raise it above music that bleeds in.", "Ignora lo que suene por debajo de este nivel. Súbela por encima de la música que se cuele.";
    gate_auto: "Automatic", "Automática";
    gate_manual: "Fixed level", "Nivel fijo";
    level_now: "Now {} dB", "Ahora {} dB";
    level_none: "No signal", "Sin señal";
    decrease: "Decrease", "Bajar";
    increase: "Increase", "Subir";
    remove_channel: "Remove this channel", "Quitar este canal";
    remove_channel_confirm: "Tap again to remove", "Toca otra vez para quitar";

    // Transcription tab
    model: "Speech model", "Modelo de voz";
    model_help: "Understands Spanish, English and sentences that mix both.", "Entiende español, inglés y frases que mezclan los dos.";
    sensitivity: "Speech sensitivity", "Sensibilidad a la voz";
    sensitivity_help: "Higher catches quiet speech, and more noise with it.", "Más alta capta voces flojas, y también más ruido.";
    vocabulary: "Vocabulary", "Vocabulario";
    vocabulary_help: "Names, cues and gear that the model should expect. Used by: {}.", "Nombres, pies y equipos que el modelo debe esperar. La usan: {}.";
    vocabulary_placeholder: "New word or name", "Palabra o nombre nuevo";
    add: "Add", "Añadir";
    remove_item: "Remove {}", "Quitar {}";
    remove_item_confirm: "Remove {}?", "¿Quitar {}?";

    // Alerts tab
    alert_visual: "Flash the window", "Destello en la ventana";
    alert_visual_help: "On every new message, stronger for keywords", "Con cada mensaje, más fuerte con palabras clave";
    alert_notification: "Notification", "Notificación";
    alert_notification_help: "A silent macOS banner", "Un aviso de macOS sin sonido";
    notifications_denied: "Notifications are switched off for OpenComm. Everything else works.", "Las notificaciones están desactivadas para OpenComm. Todo lo demás funciona.";
    alert_dock: "Dock icon", "Icono del Dock";
    alert_dock_help: "Bounces and shows the unread count", "Rebota y muestra los mensajes sin leer";
    alert_sound: "Sound", "Sonido";
    alert_sound_help: "Only on the output chosen below", "Solo en la salida elegida abajo";
    sound_output: "Sound output", "Salida del sonido";
    sound_output_help: "OpenComm never plays on another output. If this one is missing, there is no sound.", "OpenComm nunca suena por otra salida. Si esta falta, no hay sonido.";
    output_auto: "Internal speakers only", "Solo altavoces internos";
    output_auto_help: "Safe: never reaches the PA", "Seguro: nunca llega al PA";
    output_default_warning: "System output. It may feed the PA.", "Salida del sistema. Puede ir al PA.";
    output_external_warning: "Make sure that it does not feed the PA.", "Asegúrate de que no va al PA.";
    output_confirm: "Tap again to use this output", "Toca otra vez para usar esta salida";
    volume: "Volume", "Volumen";
    test_alert: "Test alert", "Probar aviso";
    test_keyword: "Test keyword alert", "Probar palabra clave";
    keywords: "Keywords", "Palabras clave";
    keywords_help: "These words raise the stronger alert. Case and accents do not matter.", "Estas palabras dan el aviso más fuerte. No importan mayúsculas ni acentos.";
    keyword_placeholder: "New keyword", "Palabra nueva";

    // Display tab
    text_size: "Text size", "Tamaño del texto";
    text_sample: "Stand by, monitores: subo el wedge en dos.", "Stand by, monitores: subo el wedge en dos.";
    time_format: "Clock", "Reloj";
    hours_24: "24 hours", "24 horas";
    hours_12: "12 hours", "12 horas";
    language: "Language", "Idioma";
    language_auto: "System", "Sistema";
    overlay_help: "A small window above other apps with the newest messages", "Una ventana pequeña sobre otras apps con lo más nuevo";
    on_top: "Keep the main window on top", "Ventana principal siempre delante";
    on_top_help: "Other apps cannot cover it", "Otras apps no pueden taparla";

    // Agents tab
    agents_enable: "Let AI agents connect", "Permitir agentes de IA";
    agents_enable_help: "MCP over HTTP, only from this computer", "MCP por HTTP, solo desde este equipo";
    agents_state: "Connection", "Conexión";
    agents_disabled: "Switched off", "Desactivada";
    port: "Port", "Puerto";
    apply: "Apply", "Aplicar";
    access: "Access", "Acceso";
    access_full: "Full", "Total";
    access_read: "Read only", "Solo lectura";
    access_help: "Read only lets agents follow the log, but not change anything.", "Solo lectura permite seguir el registro sin cambiar nada.";
    connect_agent: "Connect an agent", "Conectar un agente";
    copy_token: "Copy token", "Copiar token";
    copy_command: "Copy command for Claude Code", "Copiar comando para Claude Code";
    copy_help: "The token gives access to the comms. Share it with nobody.", "El token da acceso al intercom. No lo compartas.";
    token_copied: "Token copied", "Token copiado";
    token_missing: "There is no token yet. It is made when agents are switched on.", "Aún no hay token. Se crea al activar los agentes.";
    command_copied: "Command copied. Paste it in a terminal.", "Comando copiado. Pégalo en un terminal.";

    // Session tab
    session_current: "Current session", "Sesión actual";
    session_details: "{} messages · {}", "{} mensajes · {}";
    session_title: "Title of the new session", "Título de la sesión nueva";
    session_title_placeholder: "Date and time", "Fecha y hora";
    session_new: "New session", "Sesión nueva";
    session_new_help: "Clears the log on screen. The old session stays on disk.", "Limpia el registro en pantalla. La sesión anterior queda en el disco.";
    session_new_confirm: "Tap again for a new session", "Toca otra vez para empezar";
    session_started: "New session started", "Sesión nueva iniciada";
    export: "Export", "Exportar";
    export_help: "Writes the current session to a file.", "Escribe la sesión actual en un archivo.";
    exported: "{} messages saved in {}", "{} mensajes guardados en {}";
    open_folder: "Open sessions folder", "Abrir carpeta de sesiones";
    save_audio: "Save the audio of each message", "Guardar el audio de cada mensaje";
    save_audio_help: "About 2 MB for each minute of speech", "Unos 2 MB por minuto de voz";

    // Errors
    error_generic: "Something went wrong", "Algo salió mal";
    error_config: "This setting is not valid", "Este ajuste no es válido";
    error_config_file: "config.toml has an error. Fix it first.", "config.toml tiene un error. Corrígelo primero.";
    error_conflict: "The settings changed meanwhile. Try again.", "Los ajustes cambiaron mientras tanto. Inténtalo de nuevo.";
    error_not_found: "It no longer exists", "Ya no existe";
    error_no_input: "Choose an input device first", "Elige primero una entrada";
    error_device: "The audio device is not available", "El dispositivo de audio no está disponible";
    error_audio: "Audio error", "Error de audio";
    error_permission: "macOS does not allow it", "macOS no lo permite";
    error_model: "The speech model is not ready", "El modelo de voz no está listo";
    error_download: "The download failed", "La descarga falló";
    error_transcription: "The speech engine failed", "Falló el motor de voz";
    error_busy: "OpenComm is busy. Try again.", "OpenComm está ocupado. Inténtalo de nuevo.";
    error_io: "A file could not be read or written", "No se pudo leer o escribir un archivo";
    error_unsupported: "Not available on this system", "No disponible en este sistema";

    // Menus
    menu_capture: "Capture", "Captura";
    menu_view: "View", "Vista";
    menu_start_stop: "Start or Stop", "Iniciar o detener";
    menu_quit: "Quit OpenComm", "Salir de OpenComm";
}

pub fn error_title(code: ErrorCode, s: &'static Strings) -> &'static str {
    match code {
        ErrorCode::BadRequest | ErrorCode::InvalidConfig => s.error_config,
        ErrorCode::ConfigFileInvalid => s.error_config_file,
        ErrorCode::Conflict => s.error_conflict,
        ErrorCode::NotFound => s.error_not_found,
        ErrorCode::NoInputDevice => s.error_no_input,
        ErrorCode::DeviceNotFound | ErrorCode::DeviceAmbiguous => s.error_device,
        ErrorCode::Audio => s.error_audio,
        ErrorCode::PermissionDenied => s.error_permission,
        ErrorCode::UnknownModel | ErrorCode::ModelNotDownloaded => s.error_model,
        ErrorCode::DownloadFailed | ErrorCode::RateLimited => s.error_download,
        ErrorCode::Transcription => s.error_transcription,
        ErrorCode::Busy | ErrorCode::Timeout => s.error_busy,
        ErrorCode::Io => s.error_io,
        ErrorCode::Unsupported => s.error_unsupported,
        ErrorCode::ReadOnly
        | ErrorCode::AppNotRunning
        | ErrorCode::Internal
        | ErrorCode::Unknown => s.error_generic,
    }
}

pub fn marker_text(marker: SystemMarker, duration_ms: u32, s: &'static Strings) -> String {
    let seconds = || format!("{:.1}", f64::from(duration_ms) / 1000.);
    match marker {
        SystemMarker::CaptureStarted => s.marker_started.into(),
        SystemMarker::CaptureStopped => s.marker_stopped.into(),
        SystemMarker::DeviceLost => s.marker_device_lost.into(),
        SystemMarker::DeviceRecovered => fill(s.marker_device_recovered, &[&seconds()]),
        SystemMarker::DeviceFormatChanged => s.marker_format.into(),
        SystemMarker::AudioMissed => fill(s.marker_missed, &[&seconds()]),
        SystemMarker::TranscriptionFailed => s.marker_failed.into(),
    }
}

pub fn clock(time: DateTime<Utc>, format: TimeFormat) -> String {
    let local = time.with_timezone(&Local);
    match format {
        TimeFormat::H24 => local.format("%H:%M:%S").to_string(),
        TimeFormat::H12 => local.format("%-I:%M:%S %p").to_string(),
    }
}

pub fn elapsed(since: DateTime<Utc>) -> String {
    let total = (Utc::now() - since).num_seconds().max(0);
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    format!("{hours}:{minutes:02}:{seconds:02}")
}

pub fn megabytes(bytes: u64) -> String {
    let megabytes = bytes as f64 / 1e6;
    if megabytes < 999.5 {
        format!("{megabytes:.0} MB")
    } else {
        format!("{:.1} GB", megabytes / 1e3)
    }
}

/// The registry describes its models in English. A model that is unknown here keeps that text.
pub fn model_note(model: &ModelInfo, lang: Lang) -> &str {
    match (lang, model.id.as_str()) {
        (Lang::Es, "cohere-transcribe-2") => {
            "El más preciso con ruido, también con órdenes de una palabra. Requiere más memoria."
        }
        (Lang::Es, "parakeet-ultra") => {
            "El más rápido. Usa la lista de vocabulario. Menos preciso con ruido."
        }
        (Lang::Es, "cohere-nano") => "Para equipos con poca memoria. Menos preciso con ruido.",
        _ => &model.notes,
    }
}

pub fn kilohertz(hz: u32) -> String {
    format!("{} kHz", f64::from(hz) / 1000.)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_languages_have_every_text_and_the_same_gaps() {
        for (name, en, es) in PAIRS {
            assert!(!en.trim().is_empty() && !es.trim().is_empty(), "{name}");
            let gaps = |text: &str| text.matches("{}").count();
            assert_eq!(gaps(en), gaps(es), "{name}");
        }
    }

    #[test]
    fn the_language_follows_the_system_with_english_as_fallback() {
        assert_eq!(Lang::from_locale("es-PR"), Lang::Es);
        assert_eq!(Lang::from_locale("es_ES.UTF-8"), Lang::Es);
        assert_eq!(Lang::from_locale("en-US"), Lang::En);
        assert_eq!(Lang::from_locale("est-EE"), Lang::En);
        assert_eq!(Lang::from_locale(""), Lang::En);
        assert_eq!(Lang::resolve(UiLanguage::Es), Lang::Es);
    }

    #[test]
    fn gaps_are_filled_in_order() {
        assert_eq!(fill("{} of {}", &["1", "2"]), "1 of 2");
        assert_eq!(fill("{} and {}", &["{}"]), "{} and ");
        assert_eq!(fill("none", &["x"]), "none");
        assert_eq!(kilohertz(44_100), "44.1 kHz");
        assert_eq!(kilohertz(48_000), "48 kHz");
        assert_eq!(megabytes(527_797_280), "528 MB");
        assert_eq!(megabytes(999_600_000), "1.0 GB");
        assert_eq!(megabytes(1_404_711_296), "1.4 GB");
    }
}
