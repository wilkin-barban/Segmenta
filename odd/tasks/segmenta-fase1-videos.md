# Segmenta Fase 1 — videos: cookies del navegador, subtítulos, idioma de audio y errores explicados

Segunda fase del programa de mejora integral (tras la Fase 0, PR #1). Cierra la brecha práctica
principal de la descarga de video: los videos con sesión o con control anti-bot fallaban sin salida.
Todo el trabajo es de Segmenta; la atribución a MDM no aplica aquí (no se copió código suyo).

## Qué se hizo

- **Cookies del navegador para yt-dlp.** Nuevos ajustes `video_cookies_source`
  (`none`/`browser`/`file`), `video_cookies_browser` (chromium, chrome, firefox, brave, edge,
  opera, vivaldi, whale) y `video_cookies_file`. `MediaOptions::cookie_args()` los convierte en
  `--cookies-from-browser` / `--cookies` y `media_options()` (manager) es el único punto de
  construcción: sondeo (`media.probe`) y descarga comparten las cookies. Las cookies nunca se
  escriben en logs ni en la base: solo viajan como argumento al proceso yt-dlp. Un archivo de
  cookies inexistente se ignora en silencio (equivale a no tener cookies), igual que hace yt-dlp.
  Si el navegador está abierto y bloquea su base, el error se explica con su salida (cerrar el
  navegador o usar archivo), en `classify_backend_failure`.
- **Subtítulos.** `video_subtitles_mode` (`off`/`download`/`embed`) y `video_subtitles_lang`
  (por defecto `es.*,en.*`): descarga con `--write-subs --write-auto-subs --sub-langs …`, o
  incrustados con `--embed-subs` cuando el contenedor es mp4.
- **Idioma de audio.** `video_audio_lang`: el selector de formato prefiere la pista de audio del
  idioma (`ba[language^=es]` por delante del audio genérico), en video y en modo solo-audio.
- **Errores explicados.** `classify_backend_failure` ya cubría anti-bot, geo-bloqueo, DRM, en
  directo, privado/sesión/edad, sin formatos, ffmpeg ausente y cookies bloqueadas; se añadió la
  frase exacta actual de yt-dlp «This video is unavailable», que caía al volcado crudo por llevar
  «is» entre «video» y «unavailable». El ejecutor de descargas clasifica con la misma tabla.
- **Aviso de yt-dlp desactualizado.** `version_is_recent` contra la versión mínima conocida: si el
  yt-dlp del sistema es viejo, el sondeo lo anota en el log para que un fallo de extracción no se
  confunda con un fallo de Segmenta.
- **UI.** Página «Video» en Preferencias con los cinco ajustes (fuente de cookies, navegador,
  archivo de cookies, subtítulos e idioma, idioma de audio), con textos i18n en español e inglés y
  cobertura en `prefs_pages`. Sin funciones huérfanas: cada ajuste se lee en `media_options()`.

## Verificación

- Suite: `cargo test --workspace --no-fail-fast` 761 pasadas / 1 fallo; GUI bajo Xvfb 135 pasadas /
  1 fallo; extensión 183/183; `cargo fmt --check` y `cargo clippy -- -D warnings` limpios. El único
  fallo es `screenshots_are_written_for_both_themes` («the window produced no render node»), que
  falla igual, con el mismo mensaje, sobre `origin/main` sin estos cambios bajo la carga actual de
  la máquina: flake ambiental preexistente, no de esta fase.
- Aislamiento (Fase 0) intacto: la base real de Wilkin quedó byte a byte idéntica tras la suite
  (sha256 `f7f50012…`, mismo valor registrado en la Fase 0) con el daemon real vivo.
- En vivo, con un daemon aislado (socket y datos propios, sin tocar el real):
  - Sondeo de YouTube sin cookies → muro anti-bot con el mensaje explicado y su salida
    («enable the browser cookies in Preferences → Video…»), código 1045.
  - Con cookies de un perfil Chrome desechable y vacío, yt-dlp extrae el almacén
    («Extracted 0 cookies from chrome»): el mecanismo funciona; sin sesión real el muro sigue,
    como es de esperar. El caso «con sesión avanza» no se probó en vivo (exigiría las cookies
    reales de Wilkin) y queda cubierto por tests con ejecutor falso (el argv lleva las cookies).
  - Descarga completa de un flujo HLS público (Mux): sondeo, alta y archivo final válido
    (H.264 848×480 + AAC, 66.967.708 bytes, estado `completed`).
  - Observación fuera de alcance: con el manifiesto multi-variante de bipbop (Apple) el contador
    de bytes del pipeline de flujos creció muy por encima del tamaño final esperado; se canceló y
    no se investigó en esta fase.

## Sin verificar

- Descarga de YouTube de principio a fin con una sesión real (anti-bot): requiere las cookies del
  navegador de Wilkin; no se pidieron.
- Subtítulos incrustados en un mp4 real de YouTube: cubierto por tests de argv, no en vivo.
