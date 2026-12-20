# Segmenta Fase 3 — interfaz de usuario: ninguna capacidad sin pantalla

Cuarta fase del programa de mejora integral (tras la Fase 0, PR #1; la Fase 1, PR #2; y la
Fase 2, PR #3). El estudio encontró el patrón que ya le había pasado a remoto y a RSS:
el daemon crecía por un lado y la GUI por otro, y capacidades enteras quedaban sin
ningún control. Esta fase cruza todo el IPC contra la GUI, le da pantalla a lo que la
merece y deja el cruce como contrato vivo.

## El inventario

`docs/ipc-gui-inventory.md` clasifica los **66 métodos** que el daemon despacha:
**51 con superficie en la GUI** y **15 excepciones** con el motivo escrito (sondeos y
estados por tipo que la vista unificada `download.*` ya cubre, administración de colas
por CLI/API, multicuenta Debrid del hito3, diagnóstico de archivos sueltos,
`system.open` —que es el daemon pidiendo abrir la GUI— y `system.shutdown`).
El test `crates/segmenta-daemon/tests/ipc_inventory.rs` lo hace cumplir en las dos
direcciones: un método nuevo sin clasificar rompe la suite, y una fila `gui` cuyo
método no aparezca en las fuentes de la GUI también.

Antes de la fase había **24 capacidades sin superficie**. Diez ganan pantalla aquí;
catorce ya estaban cubiertas por otra vía o quedan como excepción documentada.

## Pantallas y controles nuevos

- **Alta por tipos.** El diálogo de alta pregunta el tipo —Automático, Archivo, Vídeo
  o audio, Torrent, Galería— y enruta a `download.add`, `media.add`, `torrent.add` o
  `gallery.add`. Un magnet o un `.torrent` es siempre torrent, y cada tipo solo muestra
  las filas que usa (la galería es solo la URL; el torrent no pide nombre ni conexiones;
  la programación vale para archivo y vídeo). La costura Debrid sigue solo en el camino
  de archivo, como estaba. Hasta ahora el diálogo solo sabía hacer `download.add` con
  la cola fija: ni un magnet pasaba la validación.
- **Paquetes completos.** La barra lateral filtra la lista por el paquete seleccionado
  (la fila «Todos los paquetes» quita el filtro; el estado vacío nombra al paquete),
  y gana **Cancelar**, **Paquete nuevo** y **Renombrar** además de Pausar/Reanudar/
  Eliminar. El detalle de una descarga permite moverla de paquete (`package.assign`).
  El daemon expone `package_id` en `DownloadView` para poder filtrar; es el único
  cambio de protocolo de la fase junto al error RSS.
- **RSS con memoria.** El daemon guarda el último error por feed (esquema **v12**:
  `last_error`/`last_error_at` en `rss_feeds`, migración aditiva con guarda de
  columna) y lo sirve en `rss.feed.list`; el panel lo muestra en la fila del feed.
  Era además una tarea abierta del hito3. Antes, el error vivía solo en la respuesta
  agregada de una comprobación manual.
- **Remoto por dispositivo.** El diálogo lista los dispositivos de `remote.devices`
  con su última actividad y un **Revocar** individual (`remote.device.revoke`), y
  **Generar código** acuña el código por dispositivo de `remote.pair.code`. El diálogo
  seguía en el modelo antiguo de token único.
- **Debrid entero.** Preferencias ofrece los cinco proveedores que el core acepta
  (faltaban TorBox, Premiumize y MegaDebrid) y **Borrar token**
  (`debrid.token.clear`). El mensaje de validación del daemon nombra ya a los cinco.
- **Conservar lo descargado.** El detalle ofrece `download.keep` para tareas pausadas,
  fallidas o pendientes: el parcial queda como archivo final, como hace la CLI.
- **Registro único de español.** El catálogo `es` mezclaba voseo («Iniciá», «Agregá»,
  «Guardalo») con el resto en tú: todo el catálogo y los literales tocados quedan en
  tú neutro. Sin rediseño: la identidad visual no cambia.

## Verificación

- Suite en la PC: fmt ✔, clippy ✔, workspace y GUI bajo Xvfb en verde (conteos en el
  PR), extensión 186/186. Aislamiento intacto: la base real de Wilkin byte a byte
  idéntica tras la suite con el daemon real vivo (verificación en el PR).
- El flake de capturas de la Fase 1 («the window produced no render node»)
  reapareció dos veces seguidas con la máquina a carga 20+ (otros frentes en
  paralelo): se verificó contra `main` limpio en las mismas condiciones —main
  pasó— y la misma prueba volvió a pasar en esta rama al repetirla, como en la
  Fase 1; es el flake ambiental conocido, no la fase. Las capturas de la ventana
  principal salen en claro y oscuro. El arnés de capturas del repo solo
  fotografía la ventana principal: los diálogos nuevos se cubren con los tests
  de comportamiento bajo Xvfb, no con capturas.

## Sin verificar / fuera de la fase

- El zoom de interfaz propio: GTK/libadwaita sigue el escalado del sistema y la app
  no ofrece zoom suyo; añadirlo sería un rediseño, fuera del alcance aprobado.
- Las excepciones del inventario no ganan pantalla a propósito: están justificadas
  una a una en el documento y el test vigila que la justificación exista.
