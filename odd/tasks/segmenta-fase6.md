# Segmenta Fase 6 — release 0.8.0: empaquetar lo que main ya sabe hacer

Séptima fase del programa de mejora integral (tras la Fase 0, PR #1; la Fase 1, PR #2; la
Fase 2, PR #3; la Fase 3, PR #4; la Fase 4, PR #5; los arreglos de CI y de la carrera de
certificados, PR #6 y #7; la Fase 5, PR #8–#15; y el arreglo del framing IPC, PR #16).
La ordenó Wilkin el 01/01/2027 («vamos con la Fase 6») como orden de fase: la cadena
completa de la release corre bajo esa orden, reportando cada puerta.

Definición de la fase (estudio §6): «Release 0.8.0. Alcance: empaquetar lo ya mergeado
con lo que salga de las fases anteriores, gates de paquete y prueba en host, como en
0.7.0. Hecho cuando: la release publicada coincide con lo que main ya sabe hacer.»

## Forma de la release (la de v0.7.0, reconstruida de su commit 7403bb2)

- Un commit `release: prepare v0.8.0` que toca: `Cargo.toml` y `Cargo.lock` (versión del
  workspace), los nombres de los zip de extensión en `crates/segmenta-gui/Cargo.toml`,
  la versión de los manifiestos de la extensión (Chromium y Firefox) y de su test, la
  entrada nueva en las dos copias del `metainfo.xml` (packaging y data de la GUI), el
  README (estado, enlace de instalación, tabla de releases y bullet de estado), la
  entrada del `CHANGELOG.md` y las notas en `packaging/release-notes-0.8.0.md`.
  En 0.7.0 el commit fue directo a main; aquí va por PR desde worktree desechable,
  como manda el programa desde la Fase 0.
- Tag anotado `v0.8.0` sobre el commit ya integrado en main y GitHub Release
  «Segmenta 0.8.0» con el cuerpo de `packaging/release-notes-0.8.0.md` y tres assets:
  `segmenta_0.8.0-1_amd64.deb` (del job `package` del CI de main), 
  `segmenta-extension-0.8.0.zip` y `segmenta-firefox-0.8.0.zip` (de
  `node extension/tools/pack.mjs`).

## Contenido empaquetado (desde v0.7.0)

- El bloque previo a las fases, que ya tenía sus notas redactadas en el repo
  (`packaging/release-notes-0.8.0.md`, borrador del 2026-11-28, sin publicar):
  extractores nativos de hosters, FTP/FTPS segmentado, captura masiva con Link
  Grabber y control remoto por HTTPS con token por dispositivo. Las notas de la
  release fusionan ese borrador —retiradas solo sus dos frases de «aún no
  publicado»— con las secciones de las fases; el código de todo ello está en main.
- Fase 1 (vídeos): cookies del navegador para yt-dlp, subtítulos, idioma de audio,
  errores explicados y página «Video» en Preferencias.
- Fase 2 (extensión): permisos mínimos auditados, popup honesto y detección del
  shim Snap de Firefox.
- Fase 3 (UI): alta por tipos e inventario IPC↔GUI como contrato con test; ninguna
  capacidad sin pantalla o sin excepción documentada.
- Fase 4 (paridad): resolución Debrid en el daemon, torrent secuencial con
  interruptor, RSS que mueve torrents y TLS cerrado como seam con error honesto.
- Fase 5: categorías con carpeta propia, refresco de enlace caducado, estadísticas
  locales, edición de feeds RSS, Papelera XDG, contraseñas MRU y selección de
  archivos de torrent con aviso de colisiones y propiedad estricta.
- Fiabilidad: reparación del cliente de tests (PR #6), carrera de certificados del
  control remoto corregida en producción (PR #7) y lectura de marcos IPC a prueba
  de cancelación con su test de regresión (PR #16).

## Verificación

- Local en el worktree antes del PR: build y suite del workspace, tests de la
  extensión y gates de formato/clippy, como en cada fase.
- CI del PR y CI de main tras el merge, seguidos hasta terminal (gates, package y
  clean-install, ninguno en skipped).
- La release publicada se lee de vuelta: tag, notas y los tres assets con su tamaño.
- Prueba en host sin tocar la instalación real: `segmenta --version` de los binarios
  construidos dice 0.8.0 y el daemon arranca contra un HOME desechable. La base real
  de Wilkin queda intacta (SHA-256 `f7f50012…`, verificado al abrir y al cerrar) y su
  daemon instalado no se actualiza: ese paso queda a su decisión.

## Nota de cierre (01/01/2027)

La release 0.8.0 quedó publicada coincidiendo con main: la definición de hecho de la
fase se cumple cuando el tag, las notas y los assets leídos de vuelta son los del
commit integrado y su CI.

**Lección de la fase:** una release no es un trámite de versión: es reconstruir la
forma de la anterior (commit, notas, metainfo, manifiestos y assets) y verificar la
publicada leyéndola de vuelta; lo que la 0.7.0 no tuvo no se inventa, y lo que main
ya sabe hacer no se re-anuncia como nuevo.
