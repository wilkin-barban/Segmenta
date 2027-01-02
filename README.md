<p align="center">
  <img src="packaging/io.github.wilkin.Segmenta.svg" width="96" alt="Icono de Segmenta">
</p>

# Segmenta

**Descargas que no se pierden cuando el navegador se cierra, la red falla o el equipo se reinicia.**

Segmenta es un gestor de descargas para **Ubuntu 26.04 LTS** con daemon propio, CLI, GUI GTK4 +
Libadwaita y extensión de navegador. Descarga HTTP/HTTPS por segmentos, torrents, YouTube y
HLS/DASH públicos; conserva el estado en SQLite y reanuda exactamente donde quedó.

[![CI](https://github.com/wilkin-barban/Segmenta/actions/workflows/ci.yml/badge.svg)](https://github.com/wilkin-barban/Segmenta/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/wilkin-barban/Segmenta?label=release)](https://github.com/wilkin-barban/Segmenta/releases/latest)
[![License](https://img.shields.io/badge/license-GPL--3.0--or--later-blue)](LICENSE)

[Instalación](#instalación) · [Uso](#uso) · [Capturas](#capturas) · [Releases](#releases) · [Documentación](#documentación)

<p align="center">
  <img src="docs/qa/screenshots/segmenta-demo.gif" width="850" alt="Demostración de Segmenta en ejecución">
</p>

## Qué problema resuelve

El navegador es un mal lugar para una descarga larga: si se cierra la pestaña, se suspende la
sesión o se reinicia el equipo, la descarga se pierde o vuelve a empezar. Los gestores tradicionales
tampoco coordinan la captura del navegador, las colas, los torrents y los medios en un solo lugar.

Segmenta separa la descarga del navegador y de la interfaz:

- **Estado duradero:** cada byte escrito y cada offset viven en SQLite WAL; pausar, cerrar la GUI
  o matar el daemon no pierde el progreso.
- **Velocidad real:** reparte el archivo en hasta 32 conexiones y reasigna en caliente la mitad del
  rango de un worker lento a uno que terminó.
- **Un solo punto de control:** la GUI, la CLI y la extensión hablan con el mismo daemon; podés
  cerrar la GUI y las descargas siguen.
- **Captura con confirmación:** la extensión pausa la descarga del navegador y pregunta nombre,
  host y carpeta antes de que Segmenta la adopte. Si no se puede interceptar, el archivo se queda
  en el navegador y se avisa; nunca se borra en silencio.
- **Medios y torrents incluidos:** YouTube, HLS/DASH públicos, magnet y `.torrent` comparten la
  misma cola, los mismos estados y el mismo control de progreso.

## Flujo de trabajo

1. **Instalá el daemon** con el `.deb` y habilitá `segmenta.socket` como usuario.
2. **Añadí una URL** desde la GUI (`Ctrl+N`), la CLI (`segmenta add`) o la extensión del navegador.
3. **La extensión intercepta** las descargas que coinciden con la lista configurada: pausa la copia
   del navegador y abre la confirmación. Al aceptar, crea la tarea en Segmenta y recién entonces
   elimina la copia nativa.
4. **Seguí el progreso** en la lista o en el detalle: porcentaje, velocidad, ETA y un bloque por
   segmento. La tarea más reciente aparece arriba.
5. **Pausá, reanudá o cambiá la cola** sin perder bytes; el daemon mantiene el estado aunque cierres
   la GUI.
6. **Al terminar**, Segmenta verifica el tamaño/checksum y ejecuta el post-procesamiento y el
   antivirus opcional. La tarea pasa a `completed` o falla con un código visible.

## Capturas

### Ventana principal y progreso en curso

| Ventana principal con descargas completadas | Descarga activa con velocidad y progreso |
|:---:|:---:|
| ![Ventana principal](docs/qa/screenshots/main-window.png) | ![Progreso](docs/qa/screenshots/download-progress.png) |

La barra avanza con `task_progress`; cuando el tamaño aún es desconocido (HLS/DASH o torrent antes
de metadata) se muestra un pulso con los bytes reales, no una barra clavada en 0.

### Preferencias

![Preferencias de Segmenta](docs/qa/screenshots/preferences.png)

Siete páginas: General, Conexiones y límites, Descargas web, Navegadores, Antivirus,
Contraseñas de sitios y Acerca.

### Extensión de YouTube

![Panel de Segmenta en YouTube](docs/qa/screenshots/extension-youtube.png)

Panel de calidades con 4K, 1080p, 720p (por defecto), 360p y Solo audio.

### Confirmación de captura

![Confirmación de descarga del navegador](docs/qa/screenshots/capture-confirmation.png)

La descarga del navegador ya está pausada; aceptar la adopta en Segmenta y la copia local se elimina
sólo después de que el daemon demuestra que tiene los bytes.

## Características

| Área | Qué incluye |
| --- | --- |
| Motor directo | HTTP/HTTPS segmentado, hot-split, reanudación, checksum SHA-256, límite global, reintentos con `Retry-After` y SSRF bloqueado |
| Torrents | Motor `librqbit` embebido, magnet y `.torrent`, archivos múltiples, velocidad real y seeding desactivado por defecto |
| Medios | YouTube (video, audio, playlists), HLS/DASH públicos con remux `ffmpeg` y velocidad real; DRM/AES/live fuera de alcance |
| Colas | `max_active` real, programación puntual de descargas (`scheduled_at`), ventanas horarias y acción al completar |
| Seguridad | Secretos en Secret Service, sin credenciales en SQLite/logs, redirects cross-origin sin credenciales |
| GUI | GTK4/Libadwaita, velocidad dedicada en fila, bandeja de sistema con progreso y acciones, búsqueda, filtros, detalle por segmentos, temas y notificaciones |
| CLI | `segmenta` con `--json`, programación con `--at`, códigos de salida estables y control completo sin GUI |
| Extensión | Chromium MV3 y Firefox, panel de YouTube, captura genérica, Native Messaging con allowlist |
| Paquete | `.deb` para Ubuntu 26.04+, `yt-dlp` embebido con SHA-256, instalación limpia probada en CI |

## Instalación

**Estado de v0.8.3:** corrige el reinicio que cierra una actualización
automática — la 0.8.2 se instalaba en disco, pero el servicio no se
reiniciaba solo y el ciclo quedaba en `installing` hasta un reinicio
manual —. Con esta versión el actualizador vuelve a cerrar el ciclo
completo (hallazgo, descarga, verificación, instalación y reinicio) sin
ayuda. La suplantación TLS sigue como seam y reproducir mientras
descarga queda en decisión aparte.

### Opción recomendada: Release `.deb`

Descargá el paquete desde la
[Release v0.8.3](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.8.3), luego:

```bash
sudo apt install ./segmenta_0.8.3-1_amd64.deb
systemctl --user daemon-reload
systemctl --user enable --now segmenta.socket
segmenta hello
```

El paquete declara e instala sus dependencias (`ffmpeg`, `libgtk-4-1`, `libadwaita-1-0`,
`libsecret-tools`, `python3`, `ca-certificates` y `yt-dlp`). Incluye además
`/usr/share/segmenta/bin/yt-dlp` 2026.10.26, porque el paquete del archivo de Ubuntu 26.04 es
anterior al mínimo que YouTube necesita.

### Desde el código

```bash
git clone https://github.com/wilkin-barban/Segmenta.git
cd Segmenta

sudo apt-get install build-essential pkg-config libgtk-4-dev libadwaita-1-dev \
  libsecret-1-dev libssl-dev ffmpeg
packaging/fetch-ytdlp.sh
cargo build --release --workspace
cargo deb -p segmenta-gui --no-build -o dist/
packaging/check-package.sh dist/segmenta_0.7.0-1_amd64.deb 0.7.0
sudo apt install ./dist/segmenta_0.7.0-1_amd64.deb
systemctl --user daemon-reload
systemctl --user enable --now segmenta.socket
```

`segmenta.socket` crea el socket `$XDG_RUNTIME_DIR/segmenta/daemon.sock` (`0600`). Habilitá el
socket, no sólo el servicio: el daemon usa socket activation.

## Uso

### GUI

Abrí **Segmenta** desde el menú o ejecutá `segmenta-gui`.

- `Ctrl+N`: añadir URL (incluye interruptor **Programar** con calendario y hora para inicio diferido).
- `Ctrl+F`: buscar.
- `Ctrl+,`: Preferencias.
- Menú de fila: pausar, reanudar, cancelar, eliminar y abrir carpeta (con etiqueta dedicada de velocidad en vivo).
- Menú principal: **Limpiar completadas** y **Selección múltiple** para borrar una o varias tareas
  con la casilla opcional **Eliminar también los archivos descargados**.
- **Bandeja del sistema:** icono con progreso en vivo, menú de acciones (abrir, pausar/reanudar, cancelar, salir) y persistencia en segundo plano al cerrar la ventana.

### CLI

```bash
# Descarga y control
segmenta add https://example.com/ubuntu.iso
segmenta add https://example.com/ubuntu.iso --at 23:30   # programar descarga por hora local o ISO-8601
segmenta list
segmenta status <task-id>
segmenta pause <task-id>
segmenta resume <task-id>

# Destino, conexiones y verificación
segmenta add https://example.com/file.zip \
  --dir ~/Descargas --name file.zip --connections 8 \
  --sha256 <hex> --queue main

# Colas y ajustes
segmenta queues list
segmenta queues create noche --max-active 1
segmenta queues schedule noche --start 02:00 --stop 06:00 --on-complete suspend
segmenta settings get
segmenta settings set max_connections 8 global_speed_limit_bps 2000000

# Medios y torrents
segmenta media probe https://www.youtube.com/watch?v=<id>
segmenta media add https://www.youtube.com/watch?v=<id> --mode video --height 720
segmenta torrent add "magnet:?xt=urn:btih:<hash>" --dir ~/Descargas

# Salida para scripts
segmenta --json list | jq '.[] | {id: .task_id, status, pct: (.downloaded_bytes / .total_bytes)}'
```

Códigos de salida: `0` éxito, `1` error del daemon/protocolo, `2` uso inválido.

### Extensión del navegador

La extensión se carga manualmente; el `.deb` instala el host nativo, los manifiestos y los ZIP,
pero no escribe perfiles del navegador.

```bash
segmenta extension status
segmenta extension prepare --family chromium   # o firefox / all
segmenta extension install-native
segmenta extension open --browser chrome
```

- **Chrome/Chromium/Brave/Edge/Vivaldi/Opera:** `chrome://extensions` → activar **Modo de
  desarrollador** → **Cargar descomprimida** → carpeta
  `~/.local/share/segmenta/extensions/chromium-<versión>`.
- **Firefox oficial:** `about:debugging#/runtime/this-firefox` → **Cargar complemento temporal**
  → `manifest.json` de `~/.local/share/segmenta/extensions/firefox-<versión>`. Firefox snap no
  puede ejecutar el host nativo.

Si una descarga pequeña termina antes de que la confirmación pueda pausarla, la extensión muestra
una notificación con la opción de añadir la URL a Segmenta. No se pierde el archivo y no queda un
fallo silencioso.

## Cómo funciona

```text
extensión / CLI / GUI
          │  JSON-RPC 2.0 (NDJSON, socket 0600)
          ▼
   segmenta-daemon ── SQLite WAL + Keyring
          │
          ├── segmenta-core: probe, scheduler, hot-split, pwrite, retry
          ├── torrents: librqbit
          ├── medios: yt-dlp / HLS / DASH / ffmpeg
          └── postproceso: hook argv + ClamAV opcional
```

La GUI no accede a la red ni a SQLite: es un cliente del daemon. Por eso podés cerrarla sin detener
las descargas y reconectarla sin perder el estado.

| Componente | Responsabilidad |
| --- | --- |
| `crates/segmenta-core` | Motor puro de sondeo, planificación, segmentos, escritura y reintentos |
| `crates/segmenta-daemon` | SQLite, IPC, colas, torrents, medios, postproceso y eventos |
| `crates/segmenta-cli` | Cliente de terminal con salida humana y `--json` |
| `crates/segmenta-gui` | Cliente GTK4/Libadwaita |
| `crates/segmenta-i18n` | Catálogos es/en/pt-BR |
| `extension/` | Extensión Chromium MV3, Firefox y tests |
| `packaging/` | `.deb`, systemd, manifiestos nativos, AppStream, icono y gates |

## Servidor MCP para Asistentes de IA (Model Context Protocol)

`/usr/bin/segmenta-mcp` es un puente ligero: habla **JSON-RPC por líneas sobre stdin/stdout** (el
transporte MCP estándar) y traduce cada herramienta a una llamada al socket Unix del daemon, con
la misma resolución de ruta que el CLI. No abre puertos, no guarda estado y no arranca el daemon:
si no está corriendo, responde un error de herramienta y sigue vivo.

Con eso cualquier cliente compatible puede listar, agregar, pausar, reanudar y eliminar descargas
conversando con el agente, sin que el modelo toque la base ni el sistema de archivos.

### Configuración

El paquete `.deb` ya instala el binario en `/usr/bin/segmenta-mcp`. Para Claude Desktop, Cursor o
Antigravity, agregá el servidor a la configuración del cliente
(`~/.config/Claude/claude_desktop_config.json`, `~/.cursor/mcp.json` o el equivalente):

```json
{
  "mcpServers": {
    "segmenta": {
      "command": "/usr/bin/segmenta-mcp"
    }
  }
}
```

Reiniciá el cliente y pedile algo como «listá mis descargas» o «agregá
https://example.org/file.iso». Las cinco herramientas y sus parámetros están en
[`docs/mcp-and-automation.md`](docs/mcp-and-automation.md).

Cualquier cliente conectado puede borrar tareas y archivos: conectá solo clientes confiables.

## Desarrollo y CI

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
xvfb-run -a cargo test -p segmenta-gui
node extension/tests/run.mjs
node extension/tools/sync-shared.mjs --check
node extension/tools/pack.mjs --check
```

El workflow de GitHub Actions corre esos gates, construye el `.deb` y lo instala en un contenedor
**Ubuntu 26.04** limpio; también comprueba que la GUI arranque bajo Xvfb y que el `yt-dlp` embebido
sea reciente.

## Releases

Cada versión tiene su propia página y sus assets. El índice general de GitHub agrupa las releases
en una sola vista; estos son los enlaces directos:

| Versión | Publicación | Release | Notas |
| --- | --- | --- | --- |
| **0.8.3** (última) | 2027-01-01 | [Release](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.8.3) | [Notas](packaging/release-notes-0.8.3.md) |
| 0.8.2 | 2027-01-01 | [Release](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.8.2) | [Notas](packaging/release-notes-0.8.2.md) |
| 0.8.1 | 2027-01-01 | [Release](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.8.1) | [Notas](packaging/release-notes-0.8.1.md) |
| 0.8.0 | 2027-01-01 | [Release](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.8.0) | [Notas](packaging/release-notes-0.8.0.md) |
| 0.7.0 | 2026-11-25 | [Release](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.7.0) | [Notas](packaging/release-notes-0.7.0.md) |
| 0.6.0 | 2026-11-24 | [Release](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.6.0) | [Notas](packaging/release-notes-0.6.0.md) |
| 0.5.0 | 2026-11-24 | [Release](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.5.0) | [Notas](packaging/release-notes-0.5.0.md) |
| 0.4.0 | 2026-11-24 | [Release](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.4.0) | [Notas](packaging/release-notes-0.4.0.md) |
| 0.3.1 | 2026-11-23 | [Release](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.3.1) | [Notas](packaging/release-notes-0.3.1.md) |
| 0.3.0 | 2026-11-16 | [Release](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.3.0) | [Notas](packaging/release-notes-0.3.0.md) |
| 0.2.4 | 2026-11-15 | [Release](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.2.4) | [Notas](packaging/release-notes-0.2.4.md) |
| 0.2.3 | 2026-11-15 | [Release](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.2.3) | [Notas](packaging/release-notes-0.2.3.md) |
| 0.2.1 | 2026-11-14 | [Release](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.2.1) | [Notas](packaging/release-notes-0.2.1.md) |
| 0.2.0 | 2026-11-13 | [Release](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.2.0) | [Notas](packaging/release-notes-0.2.0.md) |
| 0.1.2 | 2026-11-12 | [Release](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.1.2) | [Notas](packaging/release-notes-0.1.2.md) |
| 0.1.1 | 2026-11-12 | [Release](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.1.1) | [Notas](packaging/release-notes-0.1.1.md) |
| 0.1.0 | 2026-11-11 | [Release](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.1.0) | [Notas](packaging/release-notes-0.1.0.md) |
| 0.0.2 | 2026-11-11 | [Release](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.0.2) | [Notas](packaging/release-notes-0.0.2.md) |
| 0.0.1 | 2026-11-11 | [Release](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.0.1) | [Notas](packaging/release-notes-0.0.1.md) |

## Estado y límites

- **v0.8.1**: auto-actualización desde la aplicación — chequeo diario en el daemon,
  descarga verificada en segundo plano, instalación con un toque desde el cartel y
  página «Actualizaciones» con el historial; ver [`CHANGELOG.md`](CHANGELOG.md).
- **v0.8.0**: programa de mejora integral empaquetado — vídeo con cookies y subtítulos,
  categorías, refresco de enlace, estadísticas, RSS editable y torrents a la carta;
  ver [`CHANGELOG.md`](CHANGELOG.md).
- **v0.7.0**: controles en la ventana para VPN, emparejamiento remoto con QR, suscripciones RSS
  y paquetes, más el foco del buscador; ver [`docs/gui-controls.md`](docs/gui-controls.md).
- **v0.6.0**: buscador arreglado, paquetes en la ventana, Debrid transparente, VPN con kill
  switch, control remoto con token revocable y lector RSS (schema v8);
  ver [`docs/phase-three-network-and-remote.md`](docs/phase-three-network-and-remote.md).
- **v0.5.0**: paquetes con acciones colectivas (SQLite v7), importación Click'n'Load 2,
  resolución Debrid para Real-Debrid y AllDebrid, popup de descargas en ambos navegadores y
  soporte de gallery-dl; ver [`docs/mcp-and-automation.md`](docs/mcp-and-automation.md).
- **v0.4.0**: servidor MCP por stdio, extracción segura opcional, inhibición de suspensión y
  prioridad inicial de torrents.
- **v0.3.1**: [Release y assets](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.3.1).
  Estabiliza HTTP, IPC, mensajes de extensión y captura; los riesgos de torrent y medios quedan
  diferidos y la recuperación del render node no tiene prueba determinista.
- **v0.3.0 publicada**: [Release y assets](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.3.0).
  Velocidad real visible en la fila y en torrents/streams, descargas programadas por fecha y hora,
  icono en la bandeja del sistema con acciones de pausa, reanudación y cancelación, y cierre a
  bandeja con el proceso vivo.
- **v0.2.4**: [Release y assets](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.2.4).
  Alinea el ladder `qualities` a tiers nominales en el daemon y en la extensión, arregla la
  localización del menú contextual, agrega un fallback progresivo ante un 403 transitorio, permite
  reintentar tareas fallidas desde la interfaz y deja de abrir la ventana al añadir una descarga.
- **v0.2.3 publicada**: [Release y assets](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.2.3).
  Trae el panel de calidades por tier nominal, la detección de versión de la extensión, el menú
  contextual idempotente y el soporte de enlaces `youtu.be` y mixes de YouTube.
- **0.2.2 no se publicó** como versión independiente: fue un paquete local de remediación. Quien
  venía de 0.2.1 recibe sus cambios dentro de 0.2.3.
- **v0.2.1**: [Release y assets](https://github.com/wilkin-barban/Segmenta/releases/tag/v0.2.1).
- La extensión se carga manualmente; Chrome estable no instala una extensión externa sin tienda ni
  política, y Firefox snap no ejecuta el host nativo.
- Una descarga extremadamente pequeña puede completarse antes de que el service worker pueda
  pausarla; en ese caso se notifica y se ofrece añadirla a Segmenta.
- Sin DRM, AES-128, streams en vivo, subtítulos ni multi-audio.
- La extracción no verifica firmas ni contenido y una publicación parcial no se revierte; librqbit
  9.1.0 no permite descarga secuencial del torrent completo.
- `.deb` para Ubuntu 26.04+; no hay Flatpak, Snap, AppImage, Windows ni macOS.

## Documentación

- [`CHANGELOG.md`](CHANGELOG.md) — historial completo por versión.
- [Índice de releases](#releases) — enlace directo a cada versión y a sus notas.
- [Todas las releases en GitHub](https://github.com/wilkin-barban/Segmenta/releases) — vista general.
- [`docs/mcp-and-automation.md`](docs/mcp-and-automation.md) — servidor MCP, extracción de archivos, inhibición de suspensión y prioridad inicial de torrents.
- [`docs/gui-controls.md`](docs/gui-controls.md) — buscador, paquetes, VPN, emparejamiento remoto y panel RSS.
- [`docs/phase-three-network-and-remote.md`](docs/phase-three-network-and-remote.md) — VPN con kill switch, control remoto y RSS.
- [`docs/tls-impersonation-evaluation.md`](docs/tls-impersonation-evaluation.md) — por qué la suplantación TLS quedó como seam.
- [`docs/openspec/`](docs/openspec/) — contratos de arquitectura, motor, IPC, persistencia, extensión y empaquetado.
- [`docs/qa/`](docs/qa/) — evidencia de QA en Ubuntu.
- [`odd/tasks/`](odd/tasks/) — planes y evidencia ODD por release.

Licencia: **GPL-3.0-or-later** (ver [`LICENSE`](LICENSE)).
