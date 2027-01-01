//! Locale detection and message catalogs for Segmenta.
//!
//! The protocol never carries translated text: JSON-RPC keeps stable numeric `code`s and
//! the clients resolve the human text here. Catalogs are exhaustive `match`es, so the
//! compiler itself enforces parity between `en`, `es` and `pt-BR`.

use std::sync::OnceLock;

/// Supported UI languages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Locale {
    /// English, the fallback.
    En,
    /// Spanish.
    Es,
    /// Brazilian Portuguese.
    PtBr,
}

impl Locale {
    /// Stable BCP-47-ish tag (`en`, `es`, `pt-BR`).
    pub fn code(self) -> &'static str {
        match self {
            Locale::En => "en",
            Locale::Es => "es",
            Locale::PtBr => "pt-BR",
        }
    }

    /// Normalize a locale tag (`es_ES.UTF-8` → `Es`, `pt_BR` → `PtBr`).
    pub fn from_tag(tag: &str) -> Locale {
        let tag = tag.trim();
        if tag.is_empty() {
            return Locale::En;
        }
        let lowered = tag.to_ascii_lowercase().replace('_', "-");
        let language = lowered.split(['.', '@', '-']).next().unwrap_or_default();
        match language {
            "es" => Locale::Es,
            "pt" => Locale::PtBr,
            _ => Locale::En,
        }
    }

    /// Detection order of the QA: `LC_ALL`, `LC_MESSAGES`, `LANG`, then `en`.
    pub fn detect() -> Locale {
        detect_from(|name| std::env::var(name).ok())
    }
}

/// Locale cached for the process lifetime (the UI does not switch language at runtime).
pub fn current() -> Locale {
    static LOCALE: OnceLock<Locale> = OnceLock::new();
    *LOCALE.get_or_init(Locale::detect)
}

/// Detection over an injectable environment (tests never mutate the process env).
pub fn detect_from(env: impl Fn(&str) -> Option<String>) -> Locale {
    // `C`/`POSIX` mean "no localization": fall through to the next variable, then `en`.
    let candidates = ["LC_ALL", "LC_MESSAGES", "LANG"];
    for name in candidates {
        if let Some(value) = env(name) {
            let value = value.trim();
            if value.is_empty() || value == "C" || value == "POSIX" {
                continue;
            }
            let locale = Locale::from_tag(value);
            if locale != Locale::En || value.to_ascii_lowercase().starts_with("en") {
                return locale;
            }
            // An unknown language is a real answer only when it is explicit: keep
            // looking, then fall back to English.
            return Locale::En;
        }
    }
    Locale::En
}

macro_rules! catalog {
    ($( $variant:ident => { en: $en:expr, es: $es:expr, pt: $pt:expr } ),+ $(,)?) => {
        /// Every visible UI/CLI string.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Msg {
            $(
                #[doc = $en]
                $variant,
            )+
        }

        impl Msg {
            /// Every message, for parity tests.
            pub const ALL: &'static [Msg] = &[$(Msg::$variant),+];
        }

        /// Translate one message.
        pub fn tr(locale: Locale, msg: Msg) -> &'static str {
            match msg {
                $(
                    Msg::$variant => match locale {
                        Locale::En => $en,
                        Locale::Es => $es,
                        Locale::PtBr => $pt,
                    },
                )+
            }
        }
    };
}

catalog! {
    AppTitle => { en: "Segmenta", es: "Segmenta", pt: "Segmenta" },
    WindowTitle => { en: "Downloads", es: "Descargas", pt: "Downloads" },
    AddUrl => { en: "Add URL", es: "Añadir URL", pt: "Adicionar URL" },
    FilterAll => { en: "All", es: "Todas", pt: "Todas" },
    FilterActive => { en: "Active", es: "Activas", pt: "Ativas" },
    FilterPaused => { en: "Paused", es: "Pausadas", pt: "Pausadas" },
    FilterCompleted => { en: "Completed", es: "Completadas", pt: "Concluídas" },
    FilterFailed => { en: "Failed", es: "Fallidas", pt: "Com falha" },
    FilterCancelled => { en: "Cancelled", es: "Canceladas", pt: "Canceladas" },
    Queues => { en: "Queues", es: "Colas", pt: "Filas" },
    Loading => { en: "Connecting to the daemon…", es: "Conectando con el daemon…", pt: "Conectando ao daemon…" },
    EmptyTitle => { en: "No downloads yet", es: "Todavía no hay descargas", pt: "Ainda não há downloads" },
    EmptyBody => { en: "Add a URL to start downloading.", es: "Añade una URL para empezar a descargar.", pt: "Adicione uma URL para começar a baixar." },
    ErrorTitle => { en: "The daemon is not reachable", es: "No se puede contactar con el daemon", pt: "Não é possível contatar o daemon" },
    ErrorBody => { en: "Start the socket and try again:", es: "Inicia el socket e inténtalo de nuevo:", pt: "Inicie o socket e tente de novo:" },
    ErrorCommand => { en: "systemctl --user enable --now segmenta.socket", es: "systemctl --user enable --now segmenta.socket", pt: "systemctl --user enable --now segmenta.socket" },
    Retry => { en: "Retry", es: "Reintentar", pt: "Tentar de novo" },
    Reload => { en: "Reload", es: "Recargar", pt: "Recarregar" },
    Preferences => { en: "Preferences", es: "Preferencias", pt: "Preferências" },
    RemotePairing => {
        en: "Remote pairing", es: "Emparejamiento remoto", pt: "Emparelhamento remoto"
    },
    RssFeeds => { en: "RSS subscriptions", es: "Suscripciones RSS", pt: "Inscrições RSS" },
    Statistics => { en: "Statistics", es: "Estadísticas", pt: "Estatísticas" },
    StatsDownloads => { en: "Downloads", es: "Descargas", pt: "Downloads" },
    StatsBytesDownloaded => { en: "Bytes downloaded", es: "Bytes descargados", pt: "Bytes baixados" },
    StatsByStatus => { en: "By status:", es: "Por estado:", pt: "Por status:" },
    StatsByType => { en: "By type:", es: "Por tipo:", pt: "Por tipo:" },
    StatsByCategory => { en: "By category:", es: "Por categoría:", pt: "Por categoria:" },
    StatsLast30Days => { en: "Last 30 days:", es: "Últimos 30 días:", pt: "Últimos 30 dias:" },
    StatsNoCategory => { en: "No category", es: "Sin categoría", pt: "Sem categoria" },
    StatsLoadError => { en: "The statistics could not be loaded", es: "No se pudieron cargar las estadísticas", pt: "Não foi possível carregar as estatísticas" },
    CloseAction => { en: "Close", es: "Cerrar", pt: "Fechar" },
    VpnInterface => {
        en: "Network interface",
        es: "Interfaz de red",
        pt: "Interface de rede"
    },
    VpnKillSwitchHint => {
        en: "Downloads are bound to this interface; if it is down they are blocked instead of leaking.",
        es: "Las descargas se atan a esta interfaz; si está caída se bloquean en vez de filtrar la IP.",
        pt: "Os downloads são presos a esta interface; se ela cair, são bloqueados em vez de vazar."
    },
    DebridHint => {
        en: "The token is stored in the keyring, never in the settings database.",
        es: "El token se guarda en el llavero, nunca en la base de ajustes.",
        pt: "O token fica no chaveiro, nunca no banco de ajustes."
    },
    DebridProvider => {
        en: "Provider",
        es: "Proveedor",
        pt: "Provedor"
    },
    PrefsVpn => { en: "VPN", es: "VPN", pt: "VPN" },
    PrefsTorrents => { en: "Torrents", es: "Torrents", pt: "Torrents" },
    TorrentSequential => {
        en: "Sequential download",
        es: "Descarga secuencial",
        pt: "Download sequencial"
    },
    TorrentSequentialHint => {
        en: "Prioritizes the first pieces of every file, so playback can start before the torrent finishes.",
        es: "Prioriza las primeras piezas de cada archivo, para poder reproducir antes de que el torrent termine.",
        pt: "Prioriza as primeiras peças de cada arquivo, para reproduzir antes de o torrent terminar."
    },
    PrefsDebrid => { en: "Debrid", es: "Debrid", pt: "Debrid" },
    DebridToken => {
        en: "API token",
        es: "Token de API",
        pt: "Token de API"
    },
    About => { en: "About", es: "Acerca de", pt: "Sobre" },
    Quit => { en: "Quit", es: "Salir", pt: "Sair" },
    Search => { en: "Search", es: "Buscar", pt: "Pesquisar" },
    Pause => { en: "Pause", es: "Pausar", pt: "Pausar" },
    Resume => { en: "Resume", es: "Reanudar", pt: "Retomar" },
    Cancel => { en: "Cancel", es: "Cancelar", pt: "Cancelar" },
    Delete => { en: "Delete", es: "Eliminar", pt: "Excluir" },
    OpenFolder => { en: "Open folder", es: "Abrir carpeta", pt: "Abrir pasta" },
    Start => { en: "Add", es: "Añadir", pt: "Adicionar" },
    StartNow => { en: "Start now", es: "Comenzar ahora", pt: "Começar agora" },
    Destination => { en: "Destination folder", es: "Carpeta de destino", pt: "Pasta de destino" },
    ChooseFolder => { en: "Choose…", es: "Elegir…", pt: "Escolher…" },
    Filename => { en: "File name", es: "Nombre del archivo", pt: "Nome do arquivo" },
    Connections => { en: "Connections", es: "Conexiones", pt: "Conexões" },
    UrlLabel => { en: "URL", es: "URL", pt: "URL" },
    UrlRequired => { en: "Enter an http:// or https:// URL", es: "Ingresa una URL http:// o https://", pt: "Informe uma URL http:// ou https://" },
    FolderRequired => { en: "Choose a destination folder", es: "Elige una carpeta de destino", pt: "Escolha uma pasta de destino" },
    AddFailed => { en: "Could not add the download", es: "No se pudo añadir la descarga", pt: "Não foi possível adicionar o download" },
    Added => { en: "Download added", es: "Descarga añadida", pt: "Download adicionado" },
    Paused => { en: "Paused", es: "Pausada", pt: "Pausado" },
    Resumed => { en: "Resumed", es: "Reanudada", pt: "Retomado" },
    Cancelled => { en: "Cancelled", es: "Cancelada", pt: "Cancelado" },
    Deleted => { en: "Deleted", es: "Eliminada", pt: "Excluído" },
    ConfirmCancelTitle => { en: "Cancel this download?", es: "¿Cancelar esta descarga?", pt: "Cancelar este download?" },
    ConfirmCancelBody => { en: "The partial file is kept.", es: "El archivo parcial se conserva.", pt: "O arquivo parcial é mantido." },
    ConfirmDeleteTitle => { en: "Delete this task?", es: "¿Eliminar esta tarea?", pt: "Excluir esta tarefa?" },
    ConfirmDeleteBody => { en: "The task is removed from the list. The file is not touched.", es: "La tarea se elimina de la lista. El archivo no se toca.", pt: "A tarefa é removida da lista. O arquivo não é tocado." },
    Confirm => { en: "Confirm", es: "Confirmar", pt: "Confirmar" },
    Settings => { en: "Settings", es: "Configuración", pt: "Configurações" },
    DownloadFolder => { en: "Download folder", es: "Carpeta de descargas", pt: "Pasta de downloads" },
    CategoriesEnabled => { en: "Category folders", es: "Carpetas por categoría", pt: "Pastas por categoria" },
    CategoriesEnabledHint => { en: "Send each new download to the folder of its category, when one is assigned", es: "Enviar cada descarga nueva a la carpeta de su categoría, cuando tenga una asignada", pt: "Enviar cada novo download para a pasta da sua categoria, quando houver uma atribuída" },
    CategoryVideo => { en: "Video", es: "Vídeo", pt: "Vídeo" },
    CategoryAudio => { en: "Audio", es: "Audio", pt: "Áudio" },
    CategoryImages => { en: "Images", es: "Imágenes", pt: "Imagens" },
    CategoryDocuments => { en: "Documents", es: "Documentos", pt: "Documentos" },
    CategoryPrograms => { en: "Programs", es: "Programas", pt: "Programas" },
    CategoryArchives => { en: "Archives", es: "Archivos comprimidos", pt: "Arquivos compactados" },
    CategoryOther => { en: "Other", es: "Otros", pt: "Outros" },
    CategoryNoFolder => { en: "General download folder", es: "Carpeta general de descargas", pt: "Pasta geral de downloads" },
    ChooseCategoryFolder => { en: "Choose the category folder", es: "Elegir la carpeta de la categoría", pt: "Escolher a pasta da categoria" },
    SpeedLimit => { en: "Global speed limit (KiB/s, 0 = unlimited)", es: "Límite de velocidad global (KiB/s, 0 = ilimitado)", pt: "Limite global de velocidade (KiB/s, 0 = ilimitado)" },
    Autostart => { en: "Start with the session", es: "Iniciar con la sesión", pt: "Iniciar com a sessão" },
    Appearance => { en: "Appearance", es: "Apariencia", pt: "Aparência" },
    AppearanceSystem => { en: "Follow the system", es: "Seguir al sistema", pt: "Seguir o sistema" },
    AppearanceLight => { en: "Light", es: "Claro", pt: "Claro" },
    AppearanceDark => { en: "Dark", es: "Oscuro", pt: "Escuro" },
    MaxRetries => { en: "Retries", es: "Reintentos", pt: "Tentativas" },
    AllowLocal => { en: "Allow local addresses", es: "Permitir direcciones locales", pt: "Permitir endereços locais" },
    Saved => { en: "Saved", es: "Guardado", pt: "Salvo" },
    SaveFailed => { en: "Could not save", es: "No se pudo guardar", pt: "Não foi possível salvar" },
    CategoriesReadOnly => { en: "Per-category folders (read only)", es: "Carpetas por categoría (sólo lectura)", pt: "Pastas por categoria (somente leitura)" },
    SecretBackend => { en: "Secret backend", es: "Backend de secretos", pt: "Backend de segredos" },
    DaemonVersion => { en: "Daemon", es: "Daemon", pt: "Daemon" },
    CompletedNotification => { en: "Download finished", es: "Descarga terminada", pt: "Download concluído" },
    FailedNotification => { en: "Download failed", es: "Descarga fallida", pt: "Download falhou" },
    Speed => { en: "Speed", es: "Velocidad", pt: "Velocidade" },
    Eta => { en: "Remaining", es: "Restante", pt: "Restante" },
    UnknownSize => { en: "unknown", es: "desconocido", pt: "desconhecido" },
    Segments => { en: "Segments", es: "Segmentos", pt: "Segmentos" },
    NoResults => { en: "No downloads match the filter", es: "Ninguna descarga coincide con el filtro", pt: "Nenhum download corresponde ao filtro" },
    ClearSearch => { en: "Clear search", es: "Limpiar búsqueda", pt: "Limpar pesquisa" },
    ToastAdded => { en: "Added: {filename}", es: "Añadida: {filename}", pt: "Adicionado: {filename}" },
    MenuMain => { en: "Main menu", es: "Menú principal", pt: "Menu principal" },
    MenuAddTooltip => { en: "Add a download (Ctrl+N)", es: "Añadir una descarga (Ctrl+N)", pt: "Adicionar um download (Ctrl+N)" },
    InvalidListResponse => { en: "The daemon answered an invalid list: {error}", es: "Respuesta inválida del daemon al listar: {error}", pt: "Resposta inválida do daemon ao listar: {error}" },
    ConfirmCancelBodyLong => { en: "The transfer stops and the task is marked cancelled.", es: "Se detendrá la transferencia y la tarea quedará como cancelada.", pt: "A transferência para e a tarefa fica cancelada." },
    ConfirmDeleteBodyLong => { en: "The task record is removed. The downloaded file is not touched.", es: "Se borrará el registro de la tarea. El archivo descargado no se toca.", pt: "O registro da tarefa é removido. O arquivo baixado não é tocado." },
    StatusPending => { en: "Waiting", es: "En espera", pt: "Aguardando" },
    StatusProbing => { en: "Probing", es: "Analizando", pt: "Analisando" },
    StatusDownloading => { en: "Downloading", es: "Descargando", pt: "Baixando" },
    StatusPaused => { en: "Paused", es: "Pausada", pt: "Pausado" },
    StatusRetrying => { en: "Retrying", es: "Reintentando", pt: "Tentando de novo" },
    StatusVerifying => { en: "Verifying", es: "Verificando", pt: "Verificando" },
    StatusFinalizing => { en: "Finalizing", es: "Finalizando", pt: "Finalizando" },
    StatusCompleted => { en: "Completed", es: "Completada", pt: "Concluído" },
    StatusFailed => { en: "Failed", es: "Fallida", pt: "Com falha" },
    StatusCancelled => { en: "Cancelled", es: "Cancelada", pt: "Cancelado" },
    StatusUnknown => { en: "Unknown", es: "Desconocida", pt: "Desconhecido" },
    StatusQuarantined => { en: "In quarantine", es: "En cuarentena", pt: "Em quarentena" },
    QuarantineFile => { en: "Quarantined file: {}", es: "Archivo en cuarentena: {}", pt: "Arquivo em quarentena: {}" },
    ScheduledState => { en: "Scheduled {time}", es: "Programada {time}", pt: "Programado {time}" },
    ScheduledFor => { en: "Scheduled for {time}", es: "Programada para {time}", pt: "Programado para {time}" },
    Schedule => { en: "Schedule", es: "Programar", pt: "Programar" },
    ScheduleInDays => { en: "In days", es: "En días", pt: "Em dias" },
    ScheduleHint => { en: "Start the download at a specified date and time", es: "Iniciar la descarga en una fecha y hora específicas", pt: "Iniciar o download em uma data e hora específicas" },
    ScheduleDate => { en: "Date", es: "Fecha", pt: "Data" },
    ScheduleTime => { en: "Time", es: "Hora", pt: "Hora" },
    Hour => { en: "Hour", es: "Hora", pt: "Hora" },
    Minute => { en: "Minute", es: "Minuto", pt: "Minuto" },
    ScheduleWhen => { en: "When", es: "Cuándo", pt: "Quando" },
    ScheduleIn30Min => { en: "In 30 minutes", es: "En 30 minutos", pt: "Em 30 minutos" },
    ScheduleIn1Hour => { en: "In 1 hour", es: "En 1 hora", pt: "Em 1 hora" },
    ScheduleIn2Hours => { en: "In 2 hours", es: "En 2 horas", pt: "Em 2 horas" },
    ScheduleTonight => { en: "Tonight (22:00)", es: "Esta noche (22:00)", pt: "Esta noite (22:00)" },
    ScheduleTomorrow => { en: "Tomorrow (08:00)", es: "Mañana (08:00)", pt: "Amanhã (08:00)" },
    ScheduleExactDateTime => { en: "Exact date and time…", es: "Fecha y hora exacta…", pt: "Data e hora exata…" },
    ScheduleOnlyFutureAllowed => { en: "Only future dates and times are allowed", es: "Solo se permiten fechas y horas futuras", pt: "Apenas datas e horas futuras são permitidas" },
    ScheduleSummary => { en: "Will download on {day} {date} at {time}", es: "Se descargará el {day} {date} a las {time}", pt: "Será baixado {day} {date} às {time}" },
    // Add-download dialog
    AddDownloadTitle => { en: "Add download", es: "Añadir descarga", pt: "Adicionar download" },
    AddDownloadSection => { en: "Download", es: "Descarga", pt: "Download" },
    AddDownloadHint => { en: "The daemon performs the transfer; this window only sends it.", es: "La descarga la ejecuta el daemon; esta ventana sólo la envía.", pt: "O daemon faz a transferência; esta janela apenas a envia." },
    ConnectionsHint => { en: "1 to 128 parallel connections", es: "1 a 128 conexiones paralelas", pt: "1 a 128 conexões paralelas" },
    StartNowHint => { en: "If disabled, the task waits in the queue", es: "Si está desactivado, la tarea queda en espera", pt: "Se desativado, a tarefa fica na fila" },
    ChooseFolderTitle => { en: "Choose the destination folder", es: "Elegir carpeta destino", pt: "Escolher pasta de destino" },
    InvalidUrl => { en: "Enter a valid http:// or https:// URL.", es: "Escribe una URL http:// o https:// válida.", pt: "Informe uma URL http:// ou https:// válida." },
    FilenameHint => { en: "Taken from the URL when empty", es: "Se toma de la URL si está vacío", pt: "Usado da URL quando vazio" },
    // Preferences
    PrefsGeneral => { en: "General", es: "General", pt: "Geral" },
    PrefsTransfer => { en: "Transfer", es: "Transferencia", pt: "Transferência" },
    PrefsFolders => { en: "Folders", es: "Carpetas", pt: "Pastas" },
    PrefsNetwork => { en: "Proxy", es: "Proxy", pt: "Proxy" },
    PrefsBrowsers => { en: "Browsers", es: "Navegadores", pt: "Navegadores" },
    BrowserMoreActions => { en: "More actions", es: "Más acciones", pt: "Mais ações" },
    InstallNative => { en: "Install native manifest", es: "Instalar manifiesto nativo", pt: "Instalar manifesto nativo" },
    BrowserInstallHint => { en: "One step per browser: prepare the extension, then load it.", es: "Un paso por navegador: prepara la extensión y cárgala.", pt: "Um passo por navegador: prepare a extensão e carregue-a." },
    BrowserStatusOutdated => { en: "Loaded version {loaded}; the package ships {shipped}.", es: "Cargada la {loaded}; el paquete trae la {shipped}.", pt: "Carregada a {loaded}; o pacote traz a {shipped}." },
    BrowserStatusInstalledUnknownVersion => { en: "Loaded.", es: "Cargada.", pt: "Carregada." },
    BrowserStatusNotInstalled => { en: "Browser not installed.", es: "Navegador no instalado.", pt: "Navegador não instalado." },
    BrowserStatusUnsupported => { en: "Not supported ({reason}).", es: "No compatible ({reason}).", pt: "Não suportado ({reason})." },
    BrowserStatusNoManifest => { en: "Needs the native manifest.", es: "Falta el manifiesto nativo.", pt: "Falta o manifesto nativo." },
    BrowserStatusManifestOnly => { en: "Needs the extension loaded.", es: "Falta cargar la extensión.", pt: "Falta carregar a extensão." },
    BrowserStatusInstalled => { en: "Loaded ({version}).", es: "Cargada ({version}).", pt: "Carregada ({version})." },
    BrowserHowTo => { en: "How to load it", es: "Cómo cargarla", pt: "Como carregá-la" },
    BrowserStepPrepare => { en: "1. Prepare the extension and copy its path.", es: "1. Prepara la extensión y copia su ruta.", pt: "1. Prepare a extensão e copie o caminho." },
    BrowserStepOpen => { en: "2. Open the extensions page and turn on developer mode.", es: "2. Abre la página de extensiones y activa el modo de desarrollador.", pt: "2. Abra a página de extensões e ative o modo de desenvolvedor." },
    BrowserStepLoad => { en: "3. Load the folder unpacked; the ZIP itself does not work.", es: "3. Carga la carpeta descomprimida; el ZIP no sirve.", pt: "3. Carregue a pasta descompactada; o ZIP não serve." },
    ExtensionArchivesHint => { en: "Copy of the archives: /usr/share/segmenta/extensions", es: "Copia de los archivos: /usr/share/segmenta/extensions", pt: "Cópia dos arquivos: /usr/share/segmenta/extensions" },
    PrefsCapture => { en: "Web downloads", es: "Descargas web", pt: "Downloads da web" },
    PrefsSiteLogins => { en: "Site logins", es: "Contraseñas de sitios", pt: "Senhas de sites" },
    SiteLoginsHint => { en: "A login belongs to one exact origin: scheme, host and port. The password goes to the system keyring and is never shown again.", es: "Un login pertenece a un origen exacto: esquema, host y puerto. La contraseña va al llavero del sistema y no se vuelve a mostrar.", pt: "Um login pertence a uma origem exata: esquema, host e porta. A senha vai para o chaveiro do sistema e nunca é mostrada de novo." },
    SiteLoginOrigin => { en: "Origin", es: "Origen", pt: "Origem" },
    SiteLoginOriginHint => { en: "https://example.com:8443", es: "https://ejemplo.com:8443", pt: "https://exemplo.com:8443" },
    SiteLoginUsername => { en: "User name", es: "Usuario", pt: "Usuário" },
    SiteLoginPassword => { en: "Password", es: "Contraseña", pt: "Senha" },
    SiteLoginAdd => { en: "Save login", es: "Guardar login", pt: "Salvar login" },
    SiteLoginRemove => { en: "Remove", es: "Quitar", pt: "Remover" },
    SiteLoginsEmpty => { en: "No site login yet. Add one with the origin you download from.", es: "Todavía no hay contraseñas de sitios. Agrega una con el origen desde el que descargas.", pt: "Ainda não há senhas de sites. Adicione uma com a origem de onde você baixa." },
    SiteLoginLegacyNoOrigin => { en: "Saved without an origin: set it to use this login", es: "Guardado sin origen: fijalo para usar este login", pt: "Salvo sem origem: defina-a para usar este login" },
    // Extraction password wait (Fase 5, item 7)
    ExtractPasswordAction => { en: "Extraction password\u{2026}", es: "Contraseña de extracción\u{2026}", pt: "Senha de extração\u{2026}" },
    ExtractPasswordTitle => { en: "Extraction password", es: "Contraseña de extracción", pt: "Senha de extração" },
    ExtractPasswordBody => { en: "This archive is encrypted and no known password opens it. Type the password to extract it now.", es: "Este archivo está cifrado y ninguna contraseña conocida lo abre. Escribe la contraseña para extraerlo ahora.", pt: "Este arquivo está criptografado e nenhuma senha conhecida o abre. Digite a senha para extraí-lo agora." },
    ExtractPasswordField => { en: "Password", es: "Contraseña", pt: "Senha" },
    ExtractPasswordAccept => { en: "Extract", es: "Extraer", pt: "Extrair" },
    ExtractPasswordExtracting => { en: "Extracting\u{2026}", es: "Extrayendo\u{2026}", pt: "Extraindo\u{2026}" },
    ExtractPasswordDone => { en: "Archive extracted", es: "Archivo extraído", pt: "Arquivo extraído" },
    // Torrent file selection and strict ownership (Fase 5, items 8+9)
    TorrentFilesTitle => { en: "Torrent files", es: "Archivos del torrent", pt: "Arquivos do torrent" },
    TorrentFilesHint => { en: "Uncheck the files you do not want to download.", es: "Desmarca los archivos que no quieres descargar.", pt: "Desmarque os arquivos que você não quer baixar." },
    TorrentFileForeign => { en: "Already exists and does not belong to Segmenta", es: "Ya existe y no pertenece a Segmenta", pt: "Já existe e não pertence ao Segmenta" },
    TorrentCollisionTitle => { en: "Overwrite files that are not Segmenta's?", es: "¿Sobrescribir archivos que no son de Segmenta?", pt: "Substituir arquivos que não são do Segmenta?" },
    TorrentCollisionBody => { en: "These files already exist in the destination folder and do not belong to any Segmenta download:\n{files}\n\nOverwriting them cannot be undone.", es: "Estos archivos ya existen en la carpeta de destino y no pertenecen a ninguna descarga de Segmenta:\n{files}\n\nSobrescribirlos no se puede deshacer.", pt: "Estes arquivos já existem na pasta de destino e não pertencem a nenhum download do Segmenta:\n{files}\n\nSubstituí-los não pode ser desfeito." },
    TorrentOverwrite => { en: "Overwrite", es: "Sobrescribir", pt: "Substituir" },
    PrefsAntivirus => { en: "Antivirus", es: "Antivirus", pt: "Antivírus" },
    AntivirusHint => { en: "The engine (ClamAV) is external and Segmenta does not install it. With the switch on and no engine, tasks fail instead of completing; an infected file is moved to quarantine.", es: "El motor (ClamAV) es externo y Segmenta no lo instala. Con el interruptor activo y sin motor, las tareas fallan en vez de completarse; un archivo infectado se mueve a cuarentena.", pt: "O motor (ClamAV) é externo e o Segmenta não o instala. Com a opção ativa e sem motor, as tarefas falham em vez de concluir; um arquivo infectado é movido para a quarentena." },
    AntivirusEnabled => { en: "Scan each download", es: "Analizar cada descarga", pt: "Analisar cada download" },
    AntivirusEnabledHint => { en: "The scan runs before the task is marked completed", es: "El análisis corre antes de marcar la tarea como completada", pt: "A análise roda antes de marcar a tarefa como concluída" },
    AntivirusTimeout => { en: "Scan timeout", es: "Tiempo máximo del análisis", pt: "Tempo máximo da análise" },
    AntivirusTimeoutHint => { en: "Seconds, from 1 to 3600", es: "Segundos, de 1 a 3600", pt: "Segundos, de 1 a 3600" },
    AntivirusQuarantineDir => { en: "Quarantine folder", es: "Carpeta de cuarentena", pt: "Pasta de quarentena" },
    AntivirusQuarantineHint => { en: "Infected files are moved here", es: "Los archivos infectados se mueven aquí", pt: "Arquivos infectados são movidos para cá" },
    ChooseQuarantineFolder => { en: "Choose the quarantine folder", es: "Elegir carpeta de cuarentena", pt: "Escolher pasta de quarentena" },
    CaptureEnabled => { en: "Capture browser downloads", es: "Capturar descargas del navegador", pt: "Capturar downloads do navegador" },
    CaptureEnabledHint => { en: "Needs the downloads permission in the extension", es: "Requiere el permiso downloads en la extensión", pt: "Requer a permissão downloads na extensão" },
    CaptureExtensions => { en: "Captured extensions", es: "Extensiones capturadas", pt: "Extensões capturadas" },
    CaptureExtensionsHint => { en: "One per line or comma separated; r0* and r1* match by prefix", es: "Una por línea o separadas por comas; r0* y r1* coinciden por prefijo", pt: "Uma por linha ou separadas por vírgula; r0* e r1* combinam por prefixo" },
    CaptureTorrents => { en: "Capture .torrent files", es: "Capturar archivos .torrent", pt: "Capturar arquivos .torrent" },
    CaptureMagnet => { en: "Capture magnet links", es: "Capturar enlaces magnet", pt: "Capturar links magnet" },
    DomainDenylist => { en: "Never capture from", es: "Nunca capturar desde", pt: "Nunca capturar de" },
    DomainDenylistHint => { en: "One host per line; subdomains are included", es: "Un host por línea; incluye subdominios", pt: "Um host por linha; inclui subdomínios" },
    Edit => { en: "Edit", es: "Editar", pt: "Editar" },
    SaveAction => { en: "Save", es: "Guardar", pt: "Salvar" },
    PrefsConnectionsSection => { en: "Connections and limits", es: "Conexiones y límites", pt: "Conexões e limites" },
    ConnectionsPerDownload => { en: "Connections per download", es: "Conexiones por descarga", pt: "Conexões por download" },
    ConnectionsRangeHint => { en: "From 1 to 128 parallel connections", es: "De 1 a 128 conexiones paralelas", pt: "De 1 a 128 conexões paralelas" },
    SpeedLimitHint => { en: "KiB/s · 0 means no limit", es: "KiB/s · 0 significa sin límite", pt: "KiB/s · 0 significa sem limite" },
    RetriesPerTask => { en: "Retries per task", es: "Reintentos por tarea", pt: "Tentativas por tarefa" },
    RetriesHint => { en: "Out-of-range values are rejected by the daemon", es: "Los valores fuera de rango son rechazados por el daemon", pt: "Valores fora do intervalo são rejeitados pelo daemon" },
    SessionSection => { en: "Session", es: "Sesión", pt: "Sessão" },
    AutostartHint => { en: "Enable the daemon's systemd --user unit", es: "Activa la unidad systemd --user del daemon", pt: "Ativa a unidade systemd --user do daemon" },
    FolderSection => { en: "Folders", es: "Carpetas", pt: "Pastas" },
    DownloadFolderHint => { en: "The daemon uses this folder for every download", es: "El daemon usa la carpeta de descargas para todo", pt: "O daemon usa esta pasta para todos os downloads" },
    ChooseDownloadFolder => { en: "Choose the download folder", es: "Elegir carpeta de descargas", pt: "Escolher pasta de downloads" },
    CategoriesHint => { en: "Configured in the daemon; shown read-only", es: "Configuradas en el daemon; se muestran en modo lectura", pt: "Configuradas no daemon; exibidas somente leitura" },
    NoCategories => { en: "No categories configured", es: "Sin categorías configuradas", pt: "Nenhuma categoria configurada" },
    ProxyMode => { en: "Mode", es: "Modo", pt: "Modo" },
    ProxyServer => { en: "Server", es: "Servidor", pt: "Servidor" },
    ProxyHint => { en: "Loopback and private networks", es: "Direcciones de loopback y redes privadas", pt: "Endereços de loopback e redes privadas" },
    AllowLocalHint => { en: "Loopback and private networks", es: "Direcciones de loopback y redes privadas", pt: "Endereços de loopback e redes privadas" },
    License => { en: "License", es: "Licencia", pt: "Licença" },
    Website => { en: "Website", es: "Sitio web", pt: "Site" },
    ProtocolLabel => { en: "Protocol", es: "Protocolo", pt: "Protocolo" },
    ProtocolValue => { en: "JSON-RPC 2.0 over NDJSON · version 1", es: "JSON-RPC 2.0 sobre NDJSON · versión 1", pt: "JSON-RPC 2.0 sobre NDJSON · versão 1" },
    Querying => { en: "Querying…", es: "Consultando…", pt: "Consultando…" },
    InvalidDaemonResponse => { en: "Invalid response from the daemon: {error}", es: "Respuesta inválida del daemon: {error}", pt: "Resposta inválida do daemon: {error}" },
    VersionLabel => { en: "Version {}", es: "Versión {}", pt: "Versão {}" },
    AppearanceHint => { en: "Follows the system by default", es: "Sigue al sistema por defecto", pt: "Segue o sistema por padrão" },
    ConfirmDeleteFileTitle => { en: "Delete the file too?", es: "¿Eliminar también el archivo?", pt: "Excluir o arquivo também?" },
    // Safe download management (0.2.1): clean completed and batch delete
    CleanCompleted => { en: "Clean completed", es: "Limpiar completadas", pt: "Limpar concluídas" },
    CleanCompletedNone => { en: "There is no completed download to clean", es: "No hay descargas completadas que limpiar", pt: "Não há downloads concluídos para limpar" },
    CleanCompletedTitle => { en: "Clean completed downloads?", es: "¿Limpiar las descargas completadas?", pt: "Limpar os downloads concluídos?" },
    CleanCompletedBody => { en: "{count} completed task(s) leave the list. The downloaded files are kept.", es: "{count} tarea(s) completada(s) salen de la lista. Los archivos descargados se conservan.", pt: "{count} tarefa(s) concluída(s) saem da lista. Os arquivos baixados são mantidos." },
    CleanCompletedDone => { en: "{count} task(s) cleaned", es: "{count} tarea(s) limpiada(s)", pt: "{count} tarefa(s) limpa(s)" },
    CleanCompletedPartial => { en: "{count} task(s) cleaned; {failed} failed: {details}", es: "Se limpiaron {count} tarea(s); fallaron {failed}: {details}", pt: "{count} tarefa(s) limpas; {failed} falharam: {details}" },
    Cleaning => { en: "Cleaning…", es: "Limpiando…", pt: "Limpando…" },
    MultiSelect => { en: "Multi-selection", es: "Selección múltiple", pt: "Seleção múltipla" },
    MultiSelectHint => { en: "Check several tasks to delete them together", es: "Marca varias tareas para eliminarlas juntas", pt: "Marque várias tarefas para excluí-las juntas" },
    DeleteSelection => { en: "Delete selected", es: "Eliminar seleccionadas", pt: "Excluir selecionadas" },
    DeleteSelectionNone => { en: "Select at least one task first", es: "Selecciona al menos una tarea primero", pt: "Selecione ao menos uma tarefa primeiro" },
    DeleteSelectionTitle => { en: "Delete the selected tasks?", es: "¿Eliminar las tareas seleccionadas?", pt: "Excluir as tarefas selecionadas?" },
    DeleteSelectionBody => { en: "{tasks} task(s) and {files} file(s) affected. The record is removed; the files are kept unless you ask for them.", es: "{tasks} tarea(s) y {files} archivo(s) afectados. Se elimina el registro; los archivos se conservan salvo que lo pidas.", pt: "{tasks} tarefa(s) e {files} arquivo(s) afetados. O registro é removido; os arquivos são mantidos a menos que você peça." },
    DeleteSelectionActive => { en: "The selection has {count} active task(s): the daemon stops them before deleting.", es: "La selección tiene {count} tarea(s) activa(s): el daemon las detiene antes de eliminarlas.", pt: "A seleção tem {count} tarefa(s) ativa(s): o daemon as para antes de excluir." },
    DeleteFilesCheckbox => { en: "Delete the downloaded files too", es: "Eliminar también los archivos descargados", pt: "Excluir também os arquivos baixados" },
    DeleteFilesCheckboxHint => { en: "The files are removed from disk; any file that cannot be removed is reported", es: "Los archivos se borran del disco; cualquier archivo que no se pueda borrar se reporta", pt: "Os arquivos são removidos do disco; qualquer arquivo que não possa ser removido é reportado" },
    DeleteSummary => { en: "Removed {removed} task(s); deleted {files} file(s)", es: "Se eliminaron {removed} tarea(s); se borraron {files} archivo(s)", pt: "Foram removidas {removed} tarefa(s); {files} arquivo(s) apagado(s)" },
    DeleteTaskFailed => { en: "{task}: {error}", es: "{task}: {error}", pt: "{task}: {error}" },
    DeleteFileFailed => { en: "{task} ({path}): {error}", es: "{task} ({path}): {error}", pt: "{task} ({path}): {error}" },
    Deleting => { en: "Deleting…", es: "Eliminando…", pt: "Excluindo…" },
    Of => { en: "of", es: "de", pt: "de" },
    ErrRpc => { en: "The daemon answered with an error ({code}): {message}", es: "El daemon respondió con un error ({code}): {message}", pt: "O daemon respondeu com um erro ({code}): {message}" },
    ErrProtocol => { en: "Invalid response from the daemon: {detail}", es: "Respuesta inválida del daemon: {detail}", pt: "Resposta inválida do daemon: {detail}" },
    ErrThreadUnavailable => { en: "The client IPC thread is not available", es: "El hilo de IPC del cliente no está disponible", pt: "A thread de IPC do cliente não está disponível" },
    ErrTimeout => { en: "The daemon did not answer in time", es: "El daemon no respondió a tiempo", pt: "O daemon não respondeu a tempo" },
    ErrDaemonClosed => { en: "The daemon closed the connection", es: "El daemon cerró la conexión", pt: "O daemon fechou a conexão" },
    ErrLineTooLarge => { en: "The daemon sent a line that is too large", es: "El daemon envió una línea demasiado grande", pt: "O daemon enviou uma linha grande demais" },
    MediaVideoBadge => { en: "Video", es: "Video", pt: "Vídeo" },
    MediaAudioBadge => { en: "Audio", es: "Audio", pt: "Áudio" },
    MediaPlaylistBadge => { en: "Playlist", es: "Playlist", pt: "Playlist" },
    MediaTorrentBadge => { en: "Torrent", es: "Torrent", pt: "Torrent" },
    MediaTitle => { en: "Title", es: "Título", pt: "Título" },
    MediaKind => { en: "Kind", es: "Tipo", pt: "Tipo" },
    MediaFormats => { en: "video formats", es: "formatos de video", pt: "formatos de vídeo" },
    MediaAudio => { en: "audio formats", es: "formatos de audio", pt: "formatos de áudio" },
    MediaPlaylist => { en: "playlist entries", es: "entradas de playlist", pt: "entradas da playlist" },
    MediaAdded => { en: "media task added", es: "tarea de medios añadida", pt: "tarefa de mídia adicionada" },
    PrefsVideo => { en: "Video", es: "Video", pt: "Vídeo" },
    VideoSectionHint => { en: "Options applied to every video and audio download (YouTube and playlists).", es: "Opciones que se aplican a cada descarga de video y audio (YouTube y playlists).", pt: "Opções aplicadas a cada download de vídeo e áudio (YouTube e playlists)." },
    VideoCookiesSource => { en: "Cookies for videos", es: "Cookies para videos", pt: "Cookies para vídeos" },
    VideoCookiesSourceHint => { en: "For videos that need your session or ask to confirm you are not a bot. yt-dlp reads them at download time; Segmenta never stores them.", es: "Para videos que necesitan tu sesión o piden confirmar que no eres un robot. yt-dlp las lee al descargar; Segmenta nunca las guarda.", pt: "Para vídeos que precisam da sua sessão ou pedem para confirmar que você não é um robô. O yt-dlp as lê no download; o Segmenta nunca as guarda." },
    VideoCookiesNone => { en: "Do not use cookies", es: "No usar cookies", pt: "Não usar cookies" },
    VideoCookiesFromBrowser => { en: "From the browser", es: "Desde el navegador", pt: "Do navegador" },
    VideoCookiesFromFile => { en: "From a cookies file", es: "Desde un archivo de cookies", pt: "De um arquivo de cookies" },
    VideoCookiesBrowser => { en: "Browser", es: "Navegador", pt: "Navegador" },
    VideoCookiesBrowserHint => { en: "Close the browser before downloading: an open browser can lock its cookie database.", es: "Cierra el navegador antes de descargar: un navegador abierto puede bloquear su base de cookies.", pt: "Feche o navegador antes de baixar: um navegador aberto pode bloquear seu banco de cookies." },
    VideoCookiesFile => { en: "Cookies file", es: "Archivo de cookies", pt: "Arquivo de cookies" },
    VideoCookiesFileHint => { en: "A Netscape-format cookies.txt exported from your browser.", es: "Un cookies.txt en formato Netscape exportado desde tu navegador.", pt: "Um cookies.txt no formato Netscape exportado do seu navegador." },
    VideoCookiesChooseFile => { en: "Choose the cookies file", es: "Elige el archivo de cookies", pt: "Escolha o arquivo de cookies" },
    VideoSubtitlesMode => { en: "Subtitles", es: "Subtítulos", pt: "Legendas" },
    VideoSubtitlesOff => { en: "Do not download subtitles", es: "No descargar subtítulos", pt: "Não baixar legendas" },
    VideoSubtitlesDownload => { en: "Download next to the video (.srt)", es: "Descargar junto al video (.srt)", pt: "Baixar junto ao vídeo (.srt)" },
    VideoSubtitlesEmbed => { en: "Embed in the video file", es: "Incrustar en el archivo de video", pt: "Incorporar ao arquivo de vídeo" },
    VideoSubtitlesLang => { en: "Subtitle languages", es: "Idiomas de subtítulos", pt: "Idiomas das legendas" },
    VideoSubtitlesLangHint => { en: "Comma separated patterns, for example es.*,en.*", es: "Patrones separados por comas, por ejemplo es.*,en.*", pt: "Padrões separados por vírgulas, por exemplo es.*,en.*" },
    VideoAudioLang => { en: "Preferred audio language", es: "Idioma de audio preferido", pt: "Idioma de áudio preferido" },
    VideoAudioLangHint => { en: "A code such as es or es-419; empty keeps the original audio.", es: "Un código como es o es-419; vacío mantiene el audio original.", pt: "Um código como es ou es-419; vazio mantém o áudio original." },
    MediaModeUsage => { en: "mode must be video, audio or playlist", es: "el modo debe ser video, audio o playlist", pt: "o modo deve ser video, audio ou playlist" },
    ExtensionPrepareShort => { en: "Prepare", es: "Preparar", pt: "Preparar" },
    ExtensionReloadShort => { en: "Reload", es: "Recargar", pt: "Recarregar" },
    ExtensionReload => { en: "Open the extensions page and press Reload on the Segmenta card", es: "Abre la página de extensiones y pulsa Recargar en la tarjeta de Segmenta", pt: "Abra a página de extensões e clique em Recarregar no cartão da Segmenta" },
    BrowserVersionMismatch => { en: "Warning: the prepared extension is {prepared} and the package ships {shipped}; reload it.", es: "Atención: la extensión preparada es {prepared} y el paquete trae {shipped}; recárgala.", pt: "Atenção: a extensão preparada é {prepared} e o pacote traz {shipped}; recarregue-a." },
    ExtensionOpenShort => { en: "Open", es: "Abrir", pt: "Abrir" },
    ExtensionCopyShort => { en: "Copy", es: "Copiar", pt: "Copiar" },
    ExtensionPrepare => { en: "Prepare extension", es: "Preparar extensión", pt: "Preparar extensão" },
    ExtensionOpen => { en: "Open extensions page", es: "Abrir página de extensiones", pt: "Abrir página de extensões" },
    ExtensionCopyPath => { en: "Copy path", es: "Copiar ruta", pt: "Copiar caminho" },
    ExtensionPrepared => { en: "Extension prepared", es: "Extensión preparada", pt: "Extensão preparada" },
    ExtensionPathCopied => { en: "Path copied to clipboard", es: "Ruta copiada al portapapeles", pt: "Caminho copiado para a área de transferência" },
    CliExtensionStatus => { en: "Browser extension status and manifest readiness", es: "Estado de extensiones y manifiestos de navegador", pt: "Status de extensões e manifestos de navegador" },
    CliExtensionPrepare => { en: "Unzip and prepare browser extension", es: "Descomprimir y preparar extensión de navegador", pt: "Descompactar e preparar extensão de navegador" },
    CliExtensionInstallNative => { en: "Install native messaging manifests", es: "Instalar manifiestos de mensajería nativa", pt: "Instalar manifestos de mensagens nativas" },
    CliExtensionOpen => { en: "Open browser extensions page or folder", es: "Abrir página o carpeta de extensiones del navegador", pt: "Abrir página ou pasta de extensões do navegador" },
    // CLI
    CliAdded => { en: "added", es: "añadida", pt: "adicionado" },
    CliFile => { en: "file", es: "archivo", pt: "arquivo" },
    CliStatus => { en: "status", es: "estado", pt: "status" },
    CliTableId => { en: "ID", es: "ID", pt: "ID" },
    CliTableStatus => { en: "STATUS", es: "ESTADO", pt: "STATUS" },
    CliTableProgress => { en: "PROG", es: "PROG", pt: "PROG" },
    CliTableSize => { en: "SIZE", es: "TAMAÑO", pt: "TAMANHO" },
    CliTableSpeed => { en: "SPEED", es: "VELOCIDAD", pt: "VELOCIDADE" },
    CliTableEta => { en: "ETA", es: "RESTANTE", pt: "RESTANTE" },
    CliTableName => { en: "NAME", es: "NOMBRE", pt: "NOME" },
    CliNoDownloads => { en: "No downloads.", es: "No hay descargas.", pt: "Não há downloads." },
    CliNoQueues => { en: "No queues.", es: "No hay colas.", pt: "Não há filas." },
    CliPaused => { en: "paused", es: "pausada", pt: "pausado" },
    CliResumed => { en: "resumed", es: "reanudada", pt: "retomado" },
    CliCancelled => { en: "cancelled", es: "cancelada", pt: "cancelado" },
    CliDeleted => { en: "deleted", es: "eliminada", pt: "excluído" },
    CliDaemonStopped => { en: "daemon stopped", es: "daemon detenido", pt: "daemon parado" },
    CliQueueCreated => { en: "created queue", es: "cola creada", pt: "fila criada" },
    CliQueueRemoved => { en: "removed queue", es: "cola eliminada", pt: "fila removida" },
    CliHello => { en: "segmenta daemon", es: "daemon de segmenta", pt: "daemon do segmenta" },
    CliProtocol => { en: "protocol", es: "protocolo", pt: "protocolo" },
    CliUptime => { en: "uptime", es: "activo", pt: "ativo" },
    CliMemory => { en: "memory", es: "memoria", pt: "memória" },
    CliConnections => { en: "connections", es: "conexiones", pt: "conexões" },
    CliSecrets => { en: "secrets", es: "secretos", pt: "segredos" },
    CliPairUsage => { en: "expects KEY VALUE pairs", es: "espera pares CLAVE VALOR", pt: "espera pares CHAVE VALOR" },
    CliHeaderUsage => { en: "header must be \"Name: value\"", es: "la cabecera debe ser \"Nombre: valor\"", pt: "o cabeçalho deve ser \"Nome: valor\"" },
    CliShortIdUnknown => { en: "no task starting with", es: "no hay tarea que empiece con", pt: "não há tarefa começando com" },
    CliShortIdAmbiguous => { en: "matches several tasks; use a longer prefix", es: "coincide con varias tareas; usa un prefijo más largo", pt: "corresponde a várias tarefas; use um prefixo maior" },
    TrayOpenSegmenta => { en: "Open Segmenta", es: "Abrir Segmenta", pt: "Abrir Segmenta" },
    TrayQuit => { en: "Quit application", es: "Salir de la aplicación", pt: "Sair do aplicativo" },
    TrayIdle => { en: "No active downloads", es: "Sin descargas activas", pt: "Nenhum download ativo" },
    AddKind => { en: "Type", es: "Tipo", pt: "Tipo" },
    AddKindAuto => { en: "Automatic", es: "Automático", pt: "Automático" },
    AddKindFile => { en: "File", es: "Archivo", pt: "Arquivo" },
    AddKindMedia => { en: "Video or audio page", es: "Página de vídeo o audio", pt: "Página de vídeo ou áudio" },
    AddKindTorrent => { en: "Torrent", es: "Torrent", pt: "Torrent" },
    AddKindGallery => { en: "Image gallery", es: "Galería de imágenes", pt: "Galeria de imagens" },
    AddKindHint => {
        en: "A magnet link or a .torrent file is always a torrent; anything else follows this choice.",
        es: "Un enlace magnet o un archivo .torrent es siempre un torrent; lo demás sigue esta elección.",
        pt: "Um link magnet ou um arquivo .torrent é sempre um torrent; o restante segue esta escolha."
    },
    AllPackages => { en: "All packages", es: "Todos los paquetes", pt: "Todos os pacotes" },
    Packages => { en: "Packages", es: "Paquetes", pt: "Pacotes" },
    PackageSingular => { en: "Package", es: "Paquete", pt: "Pacote" },
    PackageFilterEmpty => { en: "This package has no downloads", es: "Este paquete no tiene descargas", pt: "Este pacote não tem downloads" },
    PackageNew => { en: "New package", es: "Paquete nuevo", pt: "Pacote novo" },
    PackageRename => { en: "Rename", es: "Renombrar", pt: "Renomear" },
    PackageName => { en: "Name", es: "Nombre", pt: "Nome" },
    KeepPartial => { en: "Keep downloaded part", es: "Conservar lo descargado", pt: "Manter o que foi baixado" },
    RefreshLink => { en: "Refresh link", es: "Refrescar enlace", pt: "Atualizar link" },
    RefreshLinkDone => { en: "Link refreshed: the task is queued again", es: "Enlace refrescado: la tarea vuelve a la cola", pt: "Link atualizado: a tarefa voltou para a fila" },
    DebridClearToken => { en: "Remove token", es: "Borrar token", pt: "Apagar token" },
    UpdateCurrentVersion => { en: "current version", es: "versión actual", pt: "versão atual" },
    UpdateLatestVersion => { en: "latest version", es: "última versión", pt: "versão mais recente" },
    UpdateAvailableLine => { en: "update available", es: "actualización disponible", pt: "atualização disponível" },
    UpdateUpToDate => { en: "Segmenta is up to date", es: "Segmenta está actualizado", pt: "O Segmenta está atualizado" },
    UpdatePhase => { en: "phase", es: "fase", pt: "fase" },
    UpdateLastCheck => { en: "last check", es: "última comprobación", pt: "última verificação" },
    UpdatePostponedDone => { en: "update postponed for 7 days", es: "actualización pospuesta 7 días", pt: "atualização adiada por 7 dias" },
    UpdateSkippedDone => { en: "version skipped; it will not be offered again", es: "versión saltada; no se volverá a ofrecer", pt: "versão ignorada; não será oferecida de novo" },
    UpdateNever => { en: "never", es: "nunca", pt: "nunca" },
    UpdateAvailableTitle => { en: "Segmenta {version} is available", es: "Segmenta {version} está disponible", pt: "Segmenta {version} está disponível" },
    UpdateSeeNews => { en: "See what's new and update", es: "Ver mejoras y actualizar", pt: "Ver melhorias e atualizar" },
    UpdateNow => { en: "Update now", es: "Actualizar ahora", pt: "Atualizar agora" },
    UpdateNotNow => { en: "Not now", es: "Ahora no", pt: "Agora não" },
    UpdateWhatsNew => { en: "What's new in Segmenta {version}", es: "Qué hay de nuevo en Segmenta {version}", pt: "Novidades do Segmenta {version}" },
    UpdateSeeOnGithub => { en: "See it on GitHub", es: "Verlo en GitHub", pt: "Ver no GitHub" },
    UpdateDownloadingBanner => { en: "Downloading Segmenta {version}…", es: "Descargando Segmenta {version}…", pt: "Baixando o Segmenta {version}…" },
    UpdateInstallingBanner => { en: "Installing Segmenta {version}…", es: "Instalando Segmenta {version}…", pt: "Instalando o Segmenta {version}…" },
    UpdateExtensionToast => { en: "Extension updated to {version}: reload it in your browser", es: "Extensión actualizada a la {version}: recárgala en tu navegador", pt: "Extensão atualizada para a {version}: recarregue-a no navegador" },
    UpdateOpenFolder => { en: "Open folder", es: "Abrir carpeta", pt: "Abrir pasta" },
    PrefsUpdates => { en: "Updates", es: "Actualizaciones", pt: "Atualizações" },
    UpdateCheckNow => { en: "Check now", es: "Buscar ahora", pt: "Verificar agora" },
    UpdateAutoCheck => { en: "Check for updates automatically", es: "Buscar actualizaciones automáticamente", pt: "Buscar atualizações automaticamente" },
    UpdateAutoCheckHint => { en: "Once a day, in the background; nothing is installed without asking", es: "Una vez al día, en segundo plano; nada se instala sin preguntar", pt: "Uma vez por dia, em segundo plano; nada é instalado sem perguntar" },
    UpdateSkipVersion => { en: "Skip this version", es: "Saltar esta versión", pt: "Ignorar esta versão" },
    UpdateHistoryTitle => { en: "Update history", es: "Historial de actualizaciones", pt: "Histórico de atualizações" },
    UpdateHistoryEmpty => { en: "Nothing yet: no update has been found or installed", es: "Todavía nada: no se ha encontrado ni instalado ninguna actualización", pt: "Ainda nada: nenhuma atualização foi encontrada ou instalada" },
    UpdateReadyRow => { en: "Ready to install", es: "Lista para instalar", pt: "Pronta para instalar" },
    UpdateEventFound => { en: "Update found", es: "Actualización encontrada", pt: "Atualização encontrada" },
    UpdateEventDownloaded => { en: "Package downloaded", es: "Paquete descargado", pt: "Pacote baixado" },
    UpdateEventVerified => { en: "Package verified", es: "Paquete verificado", pt: "Pacote verificado" },
    UpdateEventInstalled => { en: "Installed", es: "Instalada", pt: "Instalada" },
    UpdateEventInstallFailed => { en: "Install failed", es: "La instalación falló", pt: "A instalação falhou" },
    UpdateEventDownloadFailed => { en: "Download failed", es: "La descarga falló", pt: "O download falhou" },
    UpdateEventVerifyFailed => { en: "Verification failed", es: "La verificación falló", pt: "A verificação falhou" },
    UpdateEventPostponed => { en: "Postponed", es: "Pospuesta", pt: "Adiada" },
    UpdateEventSkipped => { en: "Skipped", es: "Saltada", pt: "Ignorada" },
    UpdateEventExtensionPrepared => { en: "Extension prepared", es: "Extensión preparada", pt: "Extensão preparada" },
    UpdateEventRollbackReady => { en: "Rollback package saved", es: "Paquete de reversión guardado", pt: "Pacote de reversão salvo" },
    UpdateEventInstallRequested => { en: "Install requested", es: "Instalación pedida", pt: "Instalação pedida" },
}

/// Localized text for a stable JSON-RPC error code.
///
/// The daemon never translates: the client resolves the code and falls back to the
/// daemon's message when the code is unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorText {
    /// 1001
    TaskNotFound,
    /// 1002
    TaskAlreadyActive,
    /// 1003
    TaskNotResumable,
    /// 1004
    InvalidUrl,
    /// 1005
    DestinationUnwritable,
    /// 1006
    DiskFull,
    /// 1007
    BlockedPrivateIp,
    /// 1008
    ChecksumMismatch,
    /// 1009
    PayloadTooLarge,
    /// 1010
    UnauthorizedPeer,
    /// 1011
    TaskNotPausable,
    /// 1021
    TooManyRedirects,
    /// 1022
    ResourceGone,
    /// 1023
    AuthRequired,
    /// 1024
    ProxyAuth,
    /// 1025
    RangeOutOfBounds,
    /// 1026
    SizeMismatch,
    /// 1027
    TruncatedResponse,
    /// 1028
    Unsupported,
    /// 1029
    Network,
    /// 1030
    Cancelled,
    /// 1031
    KeyringUnavailable,
    /// 1032
    MalformedHeader,
    /// 1089
    RefreshUnchanged,
    /// Daemon/internal failure (`-32603`, connection problems).
    Internal,
}

impl ErrorText {
    /// Localized description of a stable error code.
    pub fn from_code(code: i64) -> Option<ErrorText> {
        Some(match code {
            1001 => ErrorText::TaskNotFound,
            1002 => ErrorText::TaskAlreadyActive,
            1003 => ErrorText::TaskNotResumable,
            1004 => ErrorText::InvalidUrl,
            1005 => ErrorText::DestinationUnwritable,
            1006 => ErrorText::DiskFull,
            1007 => ErrorText::BlockedPrivateIp,
            1008 => ErrorText::ChecksumMismatch,
            1009 => ErrorText::PayloadTooLarge,
            1010 => ErrorText::UnauthorizedPeer,
            1011 => ErrorText::TaskNotPausable,
            1021 => ErrorText::TooManyRedirects,
            1022 => ErrorText::ResourceGone,
            1023 => ErrorText::AuthRequired,
            1024 => ErrorText::ProxyAuth,
            1025 => ErrorText::RangeOutOfBounds,
            1026 => ErrorText::SizeMismatch,
            1027 => ErrorText::TruncatedResponse,
            1028 => ErrorText::Unsupported,
            1029 => ErrorText::Network,
            1030 => ErrorText::Cancelled,
            1031 => ErrorText::KeyringUnavailable,
            1032 => ErrorText::MalformedHeader,
            1089 => ErrorText::RefreshUnchanged,
            -32603 | -32600 | -32601 | -32602 | -32700 => ErrorText::Internal,
            _ => return None,
        })
    }

    /// Every known code, for parity tests.
    pub const ALL: &'static [ErrorText] = &[
        ErrorText::TaskNotFound,
        ErrorText::TaskAlreadyActive,
        ErrorText::TaskNotResumable,
        ErrorText::InvalidUrl,
        ErrorText::DestinationUnwritable,
        ErrorText::DiskFull,
        ErrorText::BlockedPrivateIp,
        ErrorText::ChecksumMismatch,
        ErrorText::PayloadTooLarge,
        ErrorText::UnauthorizedPeer,
        ErrorText::TaskNotPausable,
        ErrorText::TooManyRedirects,
        ErrorText::ResourceGone,
        ErrorText::AuthRequired,
        ErrorText::ProxyAuth,
        ErrorText::RangeOutOfBounds,
        ErrorText::SizeMismatch,
        ErrorText::TruncatedResponse,
        ErrorText::Unsupported,
        ErrorText::Network,
        ErrorText::Cancelled,
        ErrorText::KeyringUnavailable,
        ErrorText::MalformedHeader,
        ErrorText::RefreshUnchanged,
        ErrorText::Internal,
    ];
}

/// Translate one error code, falling back to `None` for unknown codes.
pub fn tr_error(locale: Locale, error: ErrorText) -> &'static str {
    use ErrorText::*;
    match error {
        TaskNotFound => match locale {
            Locale::En => "The task does not exist",
            Locale::Es => "La tarea no existe",
            Locale::PtBr => "A tarefa não existe",
        },
        TaskAlreadyActive => match locale {
            Locale::En => "The task is already running",
            Locale::Es => "La tarea ya está en marcha",
            Locale::PtBr => "A tarefa já está em execução",
        },
        TaskNotResumable => match locale {
            Locale::En => "This task cannot be resumed",
            Locale::Es => "Esta tarea no se puede reanudar",
            Locale::PtBr => "Esta tarefa não pode ser retomada",
        },
        TaskNotPausable => match locale {
            Locale::En => "This task is not running and cannot be paused",
            Locale::Es => "Esta tarea no está en marcha y no se puede pausar",
            Locale::PtBr => "Esta tarefa não está em execução e não pode ser pausada",
        },
        InvalidUrl => match locale {
            Locale::En => "The URL is not a valid http(s) address",
            Locale::Es => "La URL no es una dirección http(s) válida",
            Locale::PtBr => "A URL não é um endereço http(s) válido",
        },
        DestinationUnwritable => match locale {
            Locale::En => "The destination folder is not writable",
            Locale::Es => "La carpeta de destino no tiene permisos de escritura",
            Locale::PtBr => "A pasta de destino não tem permissão de escrita",
        },
        DiskFull => match locale {
            Locale::En => "Not enough disk space",
            Locale::Es => "No hay espacio en disco",
            Locale::PtBr => "Não há espaço em disco",
        },
        BlockedPrivateIp => match locale {
            Locale::En => "The URL points to a private address (blocked for safety)",
            Locale::Es => "La URL apunta a una dirección privada (bloqueada por seguridad)",
            Locale::PtBr => "A URL aponta para um endereço privado (bloqueado por segurança)",
        },
        ChecksumMismatch => match locale {
            Locale::En => "The file checksum does not match",
            Locale::Es => "El checksum del archivo no coincide",
            Locale::PtBr => "O checksum do arquivo não confere",
        },
        PayloadTooLarge => match locale {
            Locale::En => "The request is too large",
            Locale::Es => "La petición es demasiado grande",
            Locale::PtBr => "A requisição é grande demais",
        },
        UnauthorizedPeer => match locale {
            Locale::En => "The daemon rejected this user",
            Locale::Es => "El daemon rechazó a este usuario",
            Locale::PtBr => "O daemon rejeitou este usuário",
        },
        TooManyRedirects => match locale {
            Locale::En => "Too many redirects",
            Locale::Es => "Demasiadas redirecciones",
            Locale::PtBr => "Redirecionamentos demais",
        },
        ResourceGone => match locale {
            Locale::En => "The file no longer exists on the server",
            Locale::Es => "El archivo ya no existe en el servidor",
            Locale::PtBr => "O arquivo não existe mais no servidor",
        },
        AuthRequired => match locale {
            Locale::En => "The server requires credentials",
            Locale::Es => "El servidor requiere credenciales",
            Locale::PtBr => "O servidor exige credenciais",
        },
        ProxyAuth => match locale {
            Locale::En => "The proxy requires credentials",
            Locale::Es => "El proxy requiere credenciales",
            Locale::PtBr => "O proxy exige credenciais",
        },
        RangeOutOfBounds => match locale {
            Locale::En => "The server rejected the byte range",
            Locale::Es => "El servidor rechazó el rango de bytes",
            Locale::PtBr => "O servidor rejeitou o intervalo de bytes",
        },
        SizeMismatch => match locale {
            Locale::En => "The downloaded size does not match the server",
            Locale::Es => "El tamaño descargado no coincide con el del servidor",
            Locale::PtBr => "O tamanho baixado não confere com o do servidor",
        },
        TruncatedResponse => match locale {
            Locale::En => "The connection closed before the file ended",
            Locale::Es => "La conexión se cortó antes de terminar el archivo",
            Locale::PtBr => "A conexão caiu antes de terminar o arquivo",
        },
        Unsupported => match locale {
            Locale::En => "The server answered in a way Segmenta cannot use",
            Locale::Es => "El servidor respondió de una forma que Segmenta no puede usar",
            Locale::PtBr => "O servidor respondeu de um jeito que o Segmenta não pode usar",
        },
        Network => match locale {
            Locale::En => "Network error",
            Locale::Es => "Error de red",
            Locale::PtBr => "Erro de rede",
        },
        Cancelled => match locale {
            Locale::En => "Cancelled",
            Locale::Es => "Cancelada",
            Locale::PtBr => "Cancelado",
        },
        KeyringUnavailable => match locale {
            Locale::En => "No keyring available: install libsecret-tools and unlock the keyring",
            Locale::Es => {
                "No hay llavero disponible: instala libsecret-tools y desbloquea el llavero"
            }
            Locale::PtBr => {
                "Não há chaveiro disponível: instale libsecret-tools e desbloqueie o chaveiro"
            }
        },
        MalformedHeader => match locale {
            Locale::En => "The server sent a malformed header",
            Locale::Es => "El servidor envió una cabecera malformada",
            Locale::PtBr => "O servidor enviou um cabeçalho malformado",
        },
        RefreshUnchanged => match locale {
            Locale::En => "The link could not be refreshed: no new link was obtained",
            Locale::Es => "No se pudo refrescar el enlace: no se obtuvo un enlace nuevo",
            Locale::PtBr => "Não foi possível atualizar o link: nenhum link novo foi obtido",
        },
        Internal => match locale {
            Locale::En => "Internal error",
            Locale::Es => "Error interno",
            Locale::PtBr => "Erro interno",
        },
    }
}
