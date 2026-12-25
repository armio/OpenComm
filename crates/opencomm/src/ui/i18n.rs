//! Every text of the interface, in English and Spanish.

use super::theme::Look;
use chrono::{DateTime, Local, Utc};
use gpui::App;
use opencomm_core::{
    api::{ApiError, ErrorCode, ModelInfo},
    config::{TimeFormat, UiLanguage},
    model::{LossCause, Message, SystemMarker},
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
    state_behind: "Text is late", "Con retraso";
    state_no_channel: "No channel on", "Sin canales";
    state_late_by: "Text is late: {} s", "Con retraso: {} s";
    state_slow: "Still opening", "Sigue abriendo";
    slow_help: "Can take a while", "Puede tardar";
    state_reconnecting: "Reconnecting", "Reconectando";
    no_input_device: "No input chosen", "Sin entrada elegida";
    device_format: "{} · {} ch", "{} · {} can.";

    // Top bar
    mute_alerts: "Mute alerts", "Silenciar";
    mute_short: "Mute", "Silenciar";
    alerts_muted: "Muted", "En silencio";
    muted_title: "Muted. The flash stays on.", "En silencio. El destello sigue.";
    muted_no_flash: "Alerts are muted", "Avisos en silencio";
    muted_body: "No sound and no notifications.", "Sin sonido ni notificaciones.";
    unmuted: "Alerts are on again", "Avisos activos de nuevo";
    muted_not_saved: "This is not in config.toml, because the file has an error.", "Esto no queda en config.toml, porque el archivo tiene un error.";
    text_smaller: "Smaller text", "Texto más pequeño";
    text_bigger: "Bigger text", "Texto más grande";
    overlay: "Overlay", "Flotante";
    settings: "Settings", "Ajustes";
    done: "Done", "Listo";
    back: "Back", "Atrás";

    // Channel strip
    no_channels: "No channels yet", "Aún no hay canales";
    add_channels: "Add channels", "Agregar canales";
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
    empty_stopped: "Ready. Press Start to listen.", "Todo listo. Toca Iniciar para escuchar.";
    lang_mixed: "ES+EN", "ES+EN";
    unclear: "Unclear", "Dudoso";
    late: "Late", "Con retraso";
    not_understood: "(speech, not understood)", "(alguien habló, no se entendió)";
    more_waiting: "{} more waiting", "{} más en espera";

    // Markers
    marker_started: "Capture started", "Captura iniciada";
    marker_stopped: "Capture stopped", "Captura detenida";
    marker_device_lost: "Input lost", "Entrada perdida";
    marker_device_recovered: "Input is back after {} s", "La entrada volvió tras {} s";
    marker_format: "The input format changed", "Cambió el formato de la entrada";
    marker_missed: "Audio missed: {} s", "Audio perdido: {} s";
    marker_failed: "Speech could not be transcribed", "No se pudo transcribir lo que se dijo";
    loss_overrun: "Audio missed: {} s. The computer was overloaded.", "Audio perdido: {} s. La computadora estaba sobrecargada.";
    loss_engine_busy: "Audio missed: {} s. The speech engine was too busy.", "Audio perdido: {} s. El motor de voz estaba saturado.";
    loss_paused: "No audio for {} s. The input paused, for example while the computer slept.", "Sin audio durante {} s. La entrada se pausó, por ejemplo con la computadora en reposo.";
    loss_reopened: "Audio missed: {} s. The input had to be opened again.", "Audio perdido: {} s. Hubo que abrir la entrada de nuevo.";
    loss_queue_full: "Speech lost: {} s. Too much was waiting to be transcribed.", "Voz perdida: {} s. Había demasiado en espera de transcribirse.";
    loss_too_late: "Speech lost: {} s. The transcription is too slow.", "Voz perdida: {} s. La transcripción va demasiado lenta.";
    loss_no_model: "Speech lost: {} s. No speech model was ready.", "Voz perdida: {} s. No había un modelo de voz listo.";
    loss_engine_error: "Speech lost: {} s. The speech engine failed.", "Voz perdida: {} s. Falló el motor de voz.";
    loss_shutdown: "Speech lost: {} s. OpenComm closed before it was transcribed.", "Voz perdida: {} s. OpenComm se cerró antes de transcribirla.";
    marker_no_channel: "No channel is on. Nothing is transcribed.", "Ningún canal está encendido. No se transcribe nada.";
    marker_channel_on: "A channel is on again after {}", "Hay un canal encendido de nuevo tras {}";
    marker_log_restored_plain: "The log is saved again", "El registro se guarda de nuevo";
    marker_not_running: "OpenComm was not running for {}", "OpenComm no estuvo en marcha durante {}";
    marker_log_restored: "The log is saved again after {} s", "El registro se guarda de nuevo tras {} s";

    // Problem states
    setup_input_title: "Choose the input", "Elige la entrada";
    setup_input_body: "Pick the audio interface or Dante Virtual Soundcard that carries your comms.", "Elige la interfaz de audio o la Dante Virtual Soundcard por donde llega el intercom.";
    setup_input_now: "Pick the interface that carries your comms.", "Elige la interfaz por donde llega el intercom.";
    setup_input_action: "Choose input", "Elegir entrada";
    setup_channels_title: "Choose the channels", "Elige los canales";
    setup_channels_body: "Add the inputs to transcribe. Each one is a sender in the log.", "Agrega las entradas que quieres transcribir. Cada una es un remitente en el registro.";
    setup_channels_now: "Add the inputs to transcribe.", "Agrega las entradas que quieres transcribir.";
    no_input_title: "No input is set. Nothing is heard.", "No hay entrada elegida. No se oye nada.";
    no_channel_title: "No channel is on. Nothing is transcribed.", "Ningún canal está encendido. No se transcribe nada.";
    no_channel_now: "Switch on a channel, or add one.", "Enciende un canal o agrega uno.";
    open_channels: "Open the channels", "Ver los canales";
    model_missing_title: "Download the speech model", "Descarga el modelo de voz";
    model_missing_body: "{}, {}. It runs on this computer; audio never leaves it.", "{}, {}. Funciona en esta computadora; el audio nunca sale de ella.";
    model_missing_now: "Nothing is transcribed without it.", "Sin él no se transcribe nada.";
    model_downloading_title: "Downloading the speech model", "Descargando el modelo de voz";
    model_loading_title: "Loading the speech model", "Cargando el modelo de voz";
    model_loading_body: "Speech heard now is transcribed when the model is ready.", "Lo que se diga ahora se transcribirá cuando el modelo esté listo.";
    model_loading_now: "The text comes in a moment.", "El texto llega en un momento.";
    model_failed_title: "The speech model does not work", "El modelo de voz no funciona";
    model_failed_now: "Try again, or choose another model.", "Reintenta o elige otro modelo.";
    try_again: "Try again", "Reintentar";
    choose_model: "Choose a model", "Elegir modelo";
    mic_denied_title: "macOS blocks the audio input", "macOS bloquea la entrada de audio";
    mic_denied_body: "Open System Settings, Privacy & Security, Microphone, and switch OpenComm on. Dante inputs need this too.", "Abre Ajustes del Sistema, Privacidad y seguridad, Micrófono, y activa OpenComm. Las entradas Dante también lo necesitan.";
    mic_denied_now: "Allow the microphone for OpenComm.", "Permite el micrófono a OpenComm.";
    mic_restricted_body: "A policy on this Mac blocks the microphone. Ask its administrator.", "Una política de este Mac bloquea el micrófono. Consulta a su administrador.";
    mic_restricted_now: "Ask the administrator of this Mac.", "Consulta al administrador de este Mac.";
    open_system_settings: "Open System Settings", "Abrir Ajustes del Sistema";
    device_gone_title: "{} is not connected", "{} no está conectada";
    device_gone_now: "Connect it again. The app finds it by itself.", "Conéctala de nuevo. La app la encuentra sola.";
    // The same port keeps the id, which is all that tells the two apart.
    device_twin_now: "Two inputs have this name. Use the same port, or choose the input.", "Dos entradas tienen este nombre. Usa el mismo puerto o elige la entrada.";
    device_closed_title: "{} does not open", "{} no abre";
    device_closed_now: "OpenComm keeps trying. You can choose the input again.", "OpenComm sigue intentando. Puedes elegir la entrada de nuevo.";
    device_ambiguous_title: "Two inputs are named {}", "Dos entradas se llaman {}";
    device_ambiguous_now: "Choose the one you want.", "Elige la que quieres.";
    device_in_use_title: "Another program has taken {} for itself", "Otro programa se quedó con {}";
    device_in_use_now: "Release it there, or choose another.", "Libérala allí o elige otra.";
    device_never_other: "OpenComm never switches to another input by itself.", "OpenComm nunca cambia a otra entrada por su cuenta.";
    device_waits: "OpenComm keeps trying.", "OpenComm sigue intentando.";
    device_silent_title: "{} sends no audio", "{} no envía audio";
    device_silent_now: "Check the interface and its connection.", "Revisa la interfaz y su conexión.";
    device_lost_title: "Connecting to {} again", "Reconectando con {}";
    device_lost_now: "Nothing is heard until it is back.", "No se oye nada hasta que vuelva.";
    device_lost_body: "Reconnecting by itself. OpenComm never switches to another input.", "Se reconecta sola. OpenComm nunca cambia a otra entrada.";
    the_input: "The input", "La entrada";
    config_invalid_title: "config.toml has an error", "config.toml tiene un error";
    config_invalid_line: "Line {}: {}.", "Línea {}: {}.";
    config_invalid_at: "Line {}.", "Línea {}.";
    config_invalid_key: "Setting {}.", "Ajuste {}.";
    config_invalid_more: "And {} more.", "Y {} más.";
    config_invalid_body: "The last valid settings stay active.", "Siguen activos los últimos ajustes válidos.";
    config_invalid_now: "Correct the file, or restore the last valid settings.", "Corrige el archivo o restaura los últimos ajustes válidos.";
    config_defaults_line: "Line {}: correct it, or delete the file.", "Línea {}: corrígela o borra el archivo.";
    config_defaults_now: "Correct the file, or delete it.", "Corrige el archivo o bórralo.";
    config_defaults_body: "Nothing in the file is in use: OpenComm runs with its built-in settings. Correct the file by hand, or delete it to begin again.", "Nada del archivo está en uso: OpenComm funciona con sus ajustes de fábrica. Corrige el archivo a mano o bórralo para empezar de nuevo.";
    config_unused_title: "A part of config.toml is not used", "Una parte de config.toml no se usa";
    config_unused_body: "It is above a limit. Everything else in the file is active. Correct it when there is time.", "Pasa de un límite. Todo lo demás del archivo está activo. Corrígelo cuando haya tiempo.";
    config_restore: "Restore", "Restaurar";
    config_restore_confirm: "Yes, replace it", "Sí, reemplazar";
    config_restore_help: "Restore writes the active settings to the file. The one with the error is kept as a copy.", "Restaurar escribe los ajustes activos en el archivo. El que tiene el error se guarda como copia.";
    config_restored: "config.toml is valid again", "config.toml vuelve a ser válido";
    config_backup: "The file with the error is now {}", "El archivo con el error ahora es {}";
    open_config_folder: "Open the folder", "Abrir la carpeta";
    more_count: "{} more", "{} más";
    more_problems: "{} more: {}", "{} más: {}";
    short_microphone: "No microphone", "Sin micrófono";
    short_driver: "Driver hangs", "Driver sin respuesta";
    short_input_lost: "Input lost", "Entrada perdida";
    short_ambiguous: "Choose the input", "Elige la entrada";
    short_in_use: "Input taken", "Entrada ocupada";
    short_silent: "Input silent", "Entrada sin audio";
    short_no_channel: "No channel on", "Sin canal encendido";
    short_losing: "Losing speech", "Se pierde voz";
    short_capture: "Input failed", "Falla la entrada";
    short_log: "Not saving", "No se guarda";
    short_input: "No input", "Sin entrada";
    short_model: "No model", "Sin modelo";
    short_downloading: "Model downloading", "Descargando modelo";
    short_model_failed: "Model failed", "Falla el modelo";
    short_behind: "{} s late", "{} s de atraso";
    fewer_problems: "Back to the log", "Volver al registro";
    details: "Details", "Detalles";
    hide: "Hide", "Ocultar";
    problem_driver_title: "The audio driver does not answer", "El driver de audio no responde";
    problem_driver_body: "Unplug the interface and connect it again. If that does not help, restart the computer.", "Desconecta la interfaz y conéctala de nuevo. Si no ayuda, reinicia la computadora.";
    problem_driver_now: "Unplug the interface and connect it again.", "Desconecta la interfaz y conéctala de nuevo.";
    problem_capture_title: "The input does not open", "La entrada no abre";
    problem_capture_body: "Nothing is being transcribed. Check the input and start again.", "No se está transcribiendo nada. Revisa la entrada e inicia de nuevo.";
    problem_capture_now: "Check the input and start again.", "Revisa la entrada e inicia de nuevo.";
    problem_text_files_title: "A text file is not being written", "No se está escribiendo un archivo de texto";
    problem_text_files_body: "The session is saved. The text file is written again, complete, as soon as that works.", "La sesión está guardada. El archivo de texto se escribirá de nuevo, completo, en cuanto se pueda.";
    problem_text_files_now: "Nothing is lost: the session is saved.", "No se pierde nada: la sesión está guardada.";
    problem_log_title: "Messages are not being saved", "Los mensajes no se están guardando";
    problem_log_body: "They are only in memory and are lost if OpenComm closes. It keeps trying to save them in {}.", "Están solo en memoria y se pierden si OpenComm se cierra. Sigue intentando guardarlos en {}.";
    problem_log_now: "Do not close OpenComm. Free some disk space.", "No cierres OpenComm. Libera espacio en el disco.";
    problem_behind_title: "The text is {} s late", "El texto va {} s atrasado";
    problem_behind_plain: "The transcription does not keep up", "La transcripción no da abasto";
    problem_behind_losing: "Speech is being lost. The text is {} s late", "Se está perdiendo voz. El texto va {} s atrasado";
    problem_behind_losing_plain: "Speech is being lost. The transcription does not keep up", "Se está perdiendo voz. La transcripción no da abasto";
    problem_behind_body: "This computer is too slow for the speech model. A faster model helps. Speech that waits longer than {} s is dropped, with a mark in the log.", "Esta computadora es lenta para el modelo de voz. Un modelo más rápido ayuda. La voz que espera más de {} s se descarta, con una marca en el registro.";
    problem_behind_now: "Choose a faster model.", "Elige un modelo más rápido.";
    problem_behind_lost: "Lost since OpenComm opened: {}.", "Perdidos desde que abrió OpenComm: {}.";
    problem_processor_title: "The speech model runs slowly", "El modelo de voz va lento";
    problem_processor_body: "It uses the processor instead of the graphics processor, so the text can come late. Restart OpenComm when there is a pause, or choose a faster model.", "Usa el procesador en vez del procesador gráfico, así que el texto puede llegar tarde. Reinicia OpenComm cuando haya una pausa, o elige un modelo más rápido.";
    problem_processor_now: "Restart OpenComm when there is a pause.", "Reinicia OpenComm cuando haya una pausa.";
    problem_socket_title: "Agents and the command line cannot connect", "Los agentes y la línea de comandos no pueden conectarse";
    problem_socket_body: "The transcription is not affected. MCP over HTTP still works when it is switched on.", "La transcripción no se afecta. MCP por HTTP sigue funcionando si está activado.";
    problem_socket_now: "The transcription is not affected.", "La transcripción no se afecta.";
    problem_clips_title: "The audio of the messages is not being saved", "El audio de los mensajes no se está guardando";
    problem_clips_body: "The text of the messages is not affected.", "El texto de los mensajes no se afecta.";
    problem_clips_now: "The text is not affected.", "El texto no se afecta.";
    problem_sound_title: "The alert sound does not play", "El sonido de aviso no suena";
    problem_sound_body: "The other alerts still work. Check the sound output.", "Los demás avisos funcionan. Revisa la salida del sonido.";
    problem_sound_now: "Check the sound output.", "Revisa la salida del sonido.";
    problem_download_title: "The model was not downloaded", "El modelo no se descargó";
    problem_download_body: "Try again under Speech in the settings.", "Inténtalo de nuevo en Voz, en los ajustes.";
    problem_download_now: "Try again in the settings.", "Inténtalo de nuevo en los ajustes.";

    // Causes that can be told from an English error text
    cause_disk_full: "The disk is full. Free some space.", "El disco está lleno. Libera espacio.";
    cause_no_access: "OpenComm may not use this file or folder.", "OpenComm no tiene permiso para usar este archivo o carpeta.";
    cause_network: "The server cannot be reached. Check the network of this computer.", "No se puede llegar al servidor. Revisa la red de esta computadora.";
    cause_memory: "There is not enough free memory. Close other apps or choose a smaller model.", "No hay suficiente memoria libre. Cierra otras apps o elige un modelo más pequeño.";

    // Models
    download_size: "Download {}", "Descargar {}";
    cancel: "Cancel", "Cancelar";
    use_model: "Use", "Usar";
    in_use: "In use", "En uso";
    recommended: "Recommended for this computer", "Recomendado para esta computadora";
    recommended_is: "Recommended for this computer: {}.", "Recomendado para esta computadora: {}.";
    other_models: "Other models", "Otros modelos";
    model_not_downloaded: "Not downloaded", "Sin descargar";
    model_partial: "{}% downloaded", "{} % descargado";
    model_downloading: "Downloading {}%", "Descargando {} %";
    model_downloaded: "Downloaded", "Descargado";
    model_loading: "Loading", "Cargando";
    model_ready: "Ready", "Listo";
    model_failed: "Failed", "Falló";
    runs_on_gpu: "Runs on the graphics processor (Metal)", "Corre en el procesador gráfico (Metal)";
    runs_on_processor: "Runs on the processor", "Corre en el procesador";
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
    device_ambiguous: "Several inputs have this name. Choose one.", "Varias entradas tienen este nombre. Elige una.";
    device_details: "{} channels · {}", "{} canales · {}";
    device_details_one: "{} channel · {}", "{} canal · {}";
    switch_device_confirm: "Tap again to switch. About a second is missed.", "Toca otra vez para cambiar. Se pierde un segundo.";
    device_force_confirm: "Not connected now. Tap again to use it anyway.", "No está conectado ahora. Toca otra vez para usarlo de todos modos.";
    auto_start: "Start listening when the app opens", "Escuchar al abrir la app";
    channels: "Channels", "Canales";
    listen: "Listen", "Escuchar";
    edit: "Edit", "Editar";
    add_channel: "Add a channel", "Agregar un canal";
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
    color_auto: "Automatic", "Automático";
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
    sensitivity_help: "Higher catches quiet speech, and more noise with it.", "Más alta capta voces bajas, y también más ruido.";
    max_wait: "Longest wait", "Espera máxima";
    max_wait_help: "Speech that waits longer than this for the model is dropped, so the log stays close to now.", "La voz que espera más que esto por el modelo se descarta, para que el registro no se atrase.";
    double_check: "Check doubtful text twice", "Revisar dos veces el texto dudoso";
    double_check_help: "Writes a message a second time and marks it as unclear when the two differ. The check is left out when the first time took more than about a second or when other speech waits, so on a slow computer mostly short commands are checked.", "Transcribe el mensaje otra vez y lo marca como dudoso si los dos difieren. La revisión se omite si la primera vez tardó más de un segundo, más o menos, o si hay más voz en espera; en una computadora lenta se revisan sobre todo las órdenes cortas.";
    file_only: "A few rare settings are only in the file {}: {}.", "Algunos ajustes poco comunes están solo en el archivo {}: {}.";
    vocabulary: "Vocabulary", "Vocabulario";
    vocabulary_help: "Names, cues and gear that the model should expect. Used by: {}.", "Nombres, pies y equipos que el modelo debe esperar. La usan: {}.";
    vocabulary_placeholder: "New word or name", "Palabra o nombre nuevo";
    add: "Add", "Agregar";
    remove_item: "Remove {}", "Quitar {}";
    remove_item_confirm: "Remove {}?", "¿Quitar {}?";

    // Alerts tab
    alert_visual: "Flash the window", "Destello en la ventana";
    alert_visual_help: "On every new message, stronger for keywords", "Con cada mensaje, más fuerte con palabras clave";
    alert_notification: "Notification", "Notificación";
    alert_notification_help: "A silent macOS banner", "Un aviso de macOS sin sonido";
    notifications_denied: "Notifications are switched off for OpenComm. Everything else works.", "Las notificaciones están desactivadas para OpenComm. Todo lo demás funciona.";
    notifications_not_asked: "macOS has not asked for your permission yet.", "macOS todavía no ha pedido tu permiso.";
    allow: "Allow", "Permitir";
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
    aliases: "Other spellings", "Otras formas";
    aliases_list: "Also: {}", "También: {}";
    aliases_help: "Ways the model may write it. Each one raises the same alert.", "Maneras en que el modelo puede escribirla. Cada una da el mismo aviso.";
    alias_placeholder: "New spelling", "Otra forma";
    keyword_exact: "Only as written", "Solo tal como está escrita";
    keyword_exact_help: "Without the spellings that OpenComm adds by itself, for example F-O-H or cue forty-two", "Sin las formas que OpenComm agrega por su cuenta, por ejemplo F-O-H o cue cuarenta y dos";
    keyword_is_exact: "Only as written.", "Solo tal como está escrita.";
    word_too_long: "At most {} characters", "Como máximo {} caracteres";
    word_empty: "It needs a letter or a digit", "Necesita una letra o un número";
    word_too_many: "There is only room for {}", "Solo caben {}";
    word_not_added: "“{}” was not added", "“{}” no se agregó";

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
    about: "About", "Acerca de";
    about_help: "Version {}. Free software under the GPL-3.0 licence.", "Versión {}. Software libre con licencia GPL-3.0.";
    licences: "Third-party licences", "Licencias de terceros";

    // Agents tab
    agents_enable: "Let AI agents connect", "Permitir agentes de IA";
    agents_enable_help: "MCP over HTTP, only from this computer", "MCP por HTTP, solo desde esta computadora";
    agents_state: "Connection", "Conexión";
    agents_disabled: "Switched off", "Desactivada";
    port: "Port", "Puerto";
    port_range: "From {} to {}", "De {} a {}";
    port_invalid: "Port {} is not valid", "El puerto {} no es válido";
    port_kept: "It stays {}. Use a number from {} to {}.", "Sigue siendo {}. Usa un número de {} a {}.";
    port_changed: "Agents now connect on port {}", "Los agentes ahora se conectan por el puerto {}";
    port_changed_help: "Set up again each agent that connects over HTTP: the old address no longer works.", "Configura de nuevo cada agente que se conecte por HTTP: la dirección anterior ya no funciona.";
    apply: "Apply", "Aplicar";
    access: "Access", "Acceso";
    access_full: "Full", "Total";
    access_read: "Read only", "Solo lectura";
    access_help: "Read only lets agents follow the log, but not change anything.", "Solo lectura permite seguir el registro sin cambiar nada.";
    connect_agent: "Connect an agent", "Conectar un agente";
    agent_reads: "The agent reads the transcript. If it runs on a cloud service, the words of the crew go to its provider.", "El agente lee la transcripción. Si funciona en la nube, lo que dice el equipo llega a su proveedor.";
    copy_token: "Copy token", "Copiar token";
    port_free: "Find a free port", "Buscar puerto libre";
    copy_command: "Copy MCP configuration", "Copiar configuración MCP";
    copy_help: "The token gives access to the comms. Share it with nobody.", "El token da acceso al intercom. No lo compartas.";
    token_copied: "Token copied", "Token copiado";
    token_missing: "There is no token yet. It is made when agents are switched on.", "Aún no hay token. Se crea al activar los agentes.";
    command_copied: "Copied. Paste it into the MCP settings of your agent.", "Copiado. Pégalo en los ajustes MCP de tu agente.";
    move_app_title: "Move OpenComm to Applications first", "Primero mueve OpenComm a Aplicaciones";
    move_app_body: "It runs from a temporary place, so nothing was copied: an agent would not find it later. Quit, move the app, open it again.", "Está abierta desde un lugar temporal, así que no se copió nada: un agente no la encontraría después. Cierra la app, muévela y ábrela de nuevo.";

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
    error_ambiguous: "Several devices have this name", "Varios dispositivos tienen este nombre";
    error_audio: "Audio error", "Error de audio";
    error_permission: "macOS does not allow it", "macOS no lo permite";
    error_model: "The speech model is not ready", "El modelo de voz no está listo";
    error_download: "The download failed", "La descarga falló";
    error_transcription: "The speech engine failed", "Falló el motor de voz";
    error_busy: "OpenComm is busy. Try again.", "OpenComm está ocupado. Inténtalo de nuevo.";
    error_io: "A file could not be read or written", "No se pudo leer o escribir un archivo";
    error_unsupported: "Not available on this system", "No disponible en este sistema";

    // Menus
    // When the app cannot start
    start_failed_title: "OpenComm cannot start", "OpenComm no puede iniciar";
    start_failed_body: "Folder: {}\nDetails: {}", "Carpeta: {}\nDetalles: {}";

    menu_capture: "Capture", "Captura";
    menu_view: "View", "Vista";
    menu_start_stop: "Start or Stop", "Iniciar o detener";
    show_main: "Show main window", "Mostrar ventana principal";
    menu_quit: "Quit OpenComm", "Salir de OpenComm";
}

pub fn error_title(code: ErrorCode, s: &'static Strings) -> &'static str {
    match code {
        ErrorCode::BadRequest | ErrorCode::InvalidConfig => s.error_config,
        ErrorCode::ConfigFileInvalid => s.error_config_file,
        ErrorCode::Conflict => s.error_conflict,
        ErrorCode::NotFound => s.error_not_found,
        ErrorCode::NoInputDevice => s.error_no_input,
        ErrorCode::DeviceNotFound => s.error_device,
        ErrorCode::DeviceAmbiguous => s.error_ambiguous,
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

/// What a marker in the log says. `loss` is unknown in the logs of older versions.
pub fn marker_text(message: &Message, s: &'static Strings) -> String {
    let seconds = || format!("{:.1}", f64::from(message.duration_ms) / 1000.);
    if let Some(cause) = message.loss {
        let template = match cause {
            LossCause::Overrun => s.loss_overrun,
            LossCause::EngineBusy => s.loss_engine_busy,
            LossCause::Paused => s.loss_paused,
            LossCause::Reopened => s.loss_reopened,
            LossCause::QueueFull => s.loss_queue_full,
            LossCause::TooLate => s.loss_too_late,
            LossCause::NoModel => s.loss_no_model,
            LossCause::EngineError => s.loss_engine_error,
            LossCause::Shutdown => s.loss_shutdown,
        };
        return fill(template, &[&seconds()]);
    }
    match message.marker {
        Some(SystemMarker::CaptureStarted) => s.marker_started.into(),
        Some(SystemMarker::CaptureStopped) => s.marker_stopped.into(),
        Some(SystemMarker::DeviceLost) => s.marker_device_lost.into(),
        Some(SystemMarker::DeviceRecovered) => fill(s.marker_device_recovered, &[&seconds()]),
        Some(SystemMarker::DeviceFormatChanged) => s.marker_format.into(),
        Some(SystemMarker::AudioMissed) => fill(s.marker_missed, &[&seconds()]),
        Some(SystemMarker::TranscriptionFailed) => s.marker_failed.into(),
        Some(SystemMarker::LogRestored) if message.duration_ms == 0 => {
            s.marker_log_restored_plain.into()
        }
        Some(SystemMarker::LogRestored) => fill(s.marker_log_restored, &[&seconds()]),
        Some(SystemMarker::AppNotRunning) => {
            fill(s.marker_not_running, &[&length(message.duration_ms)])
        }
        Some(SystemMarker::NoChannelOn) => s.marker_no_channel.into(),
        Some(SystemMarker::ChannelOn) => fill(s.marker_channel_on, &[&length(message.duration_ms)]),
        None => message.text.clone(),
    }
}

/// A long time in words that are read at once: seconds, or minutes from two minutes on.
fn length(ms: u32) -> String {
    let seconds = ms / 1000;
    match seconds {
        0..120 => format!("{seconds} s"),
        120..3600 => format!("{} min", seconds / 60),
        _ => format!("{} h {} min", seconds / 3600, seconds / 60 % 60),
    }
}

/// What kind of work an error text is about. The same words can mean something else elsewhere: a
/// folder can be called "Network", and an audio device has a connection too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Work {
    /// Only a download uses the network.
    Download,
    Other,
}

/// Why a request failed: the common causes in the language of the interface, then the exact text of
/// the app, which is English.
pub fn explain(error: &ApiError, s: &'static Strings) -> String {
    let exact = match error.issues.first() {
        Some(issue) => issue.to_string(),
        None => error.message.clone(),
    };
    let work = match error.code {
        ErrorCode::DownloadFailed | ErrorCode::RateLimited => Work::Download,
        _ => Work::Other,
    };
    match cause(&exact, work, s) {
        Some(cause) => format!("{cause}\n{exact}"),
        None => exact,
    }
}

/// The common causes in an English error text, in the language of the interface. The text itself is
/// shown below it.
pub fn cause(error: &str, work: Work, s: &'static Strings) -> Option<&'static str> {
    let error = error.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| error.contains(word));
    if has(&["no space left", "disk full", "disk is full", "os error 28"]) {
        Some(s.cause_disk_full)
    } else if has(&["permission denied", "read-only file system", "os error 13"]) {
        Some(s.cause_no_access)
    } else if has(&["out of memory", "not enough memory", "free memory"]) {
        Some(s.cause_memory)
    } else if work == Work::Download
        && has(&[
            "connection",
            "connect to",
            "dns error",
            "network is",
            "network error",
            "timed out",
            "timeout",
            "unreachable",
            "resolve host",
            "lookup address",
        ])
    {
        Some(s.cause_network)
    } else {
        None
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
        (Lang::Es, "cohere-nano") => "Para computadoras con poca memoria. Menos preciso con ruido.",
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
    fn each_cause_of_a_loss_has_its_own_text() {
        use LossCause::*;
        let mut message = super::super::log::tests::message(1, Some(1), "English text");
        message.marker = Some(SystemMarker::AudioMissed);
        message.duration_ms = 2500;
        for s in [&EN, &ES] {
            message.loss = None;
            let mut texts = vec![marker_text(&message, s)];
            for cause in [
                Overrun,
                EngineBusy,
                Paused,
                Reopened,
                QueueFull,
                TooLate,
                NoModel,
                EngineError,
                Shutdown,
            ] {
                message.loss = Some(cause);
                texts.push(marker_text(&message, s));
            }
            assert!(texts.iter().all(|text| text.contains("2.5 s")), "{texts:?}");
            texts.sort();
            texts.dedup();
            assert_eq!(texts.len(), 10);
        }
    }

    #[test]
    fn the_markers_about_the_channels_are_told_in_both_languages() {
        let mut message = super::super::log::tests::message(1, None, "English text");
        message.duration_ms = 150_000;
        let mut told = |marker, s| {
            message.marker = Some(marker);
            marker_text(&message, s)
        };
        assert_eq!(
            told(SystemMarker::NoChannelOn, &EN),
            "No channel is on. Nothing is transcribed."
        );
        assert_eq!(
            told(SystemMarker::NoChannelOn, &ES),
            "Ningún canal está encendido. No se transcribe nada."
        );
        assert_eq!(
            told(SystemMarker::ChannelOn, &EN),
            "A channel is on again after 2 min"
        );
        assert_eq!(
            told(SystemMarker::ChannelOn, &ES),
            "Hay un canal encendido de nuevo tras 2 min"
        );
    }

    #[test]
    fn common_causes_are_told_in_the_language_of_the_user() {
        let told = |error| cause(error, Work::Download, &ES);
        assert_eq!(
            told("write: No space left on device (os error 28)"),
            Some(ES.cause_disk_full)
        );
        assert_eq!(
            told("huggingface.co: the connection was closed after 612 MB"),
            Some(ES.cause_network)
        );
        assert_eq!(told("the checksum differs"), None);
    }

    #[test]
    fn the_network_is_blamed_only_for_a_download() {
        for error in [
            "cannot resolve OPENCOMM_HOME: current directory gone",
            "cannot open /Volumes/Network Shows/a.jsonl: Input/output error (os error 5)",
            "the connection to the audio server was lost",
        ] {
            assert_eq!(cause(error, Work::Other, &EN), None, "{error}");
            let error = ApiError::new(ErrorCode::Audio, error);
            assert_eq!(explain(&error, &EN), error.message);
        }
        // A model can be in such a folder too.
        let error = "cannot open /Volumes/Network Shows/model.gguf: Input/output error";
        assert_eq!(cause(error, Work::Download, &EN), None);
        let error = ApiError::new(ErrorCode::DownloadFailed, "dns error: no such name");
        assert!(explain(&error, &EN).starts_with(EN.cause_network));
    }

    #[test]
    fn an_error_in_the_whole_file_names_no_path() {
        let told = |path: &str, line| {
            let mut issue = opencomm_core::config::ConfigIssue::new(path, "TOML syntax: extra `=`");
            issue.line = line;
            let error = ApiError::new(ErrorCode::ConfigFileInvalid, "the file is not valid");
            explain(&error.issues(vec![issue]), &EN)
        };
        assert_eq!(told(".", Some(19)), "line 19: TOML syntax: extra `=`");
        assert_eq!(told(".", None), "TOML syntax: extra `=`");
        // A path that says something stays.
        let named = told("mcp.port", Some(4));
        assert_eq!(named, "line 4: mcp.port: TOML syntax: extra `=`");
    }

    #[test]
    fn a_long_gap_is_told_in_minutes() {
        let told = [4_900, 119_000, 120_000, 1_000_000, 5_400_000].map(length);
        assert_eq!(told, ["4 s", "119 s", "2 min", "16 min", "1 h 30 min"]);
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
