# Controles de la ventana

Estado: v0.7.0. Contrato y evidencia: [`odd/tasks/segmenta-v0.7.0-gui-controles.md`](../odd/tasks/segmenta-v0.7.0-gui-controles.md).

## Buscador

El botón de la lupa abre la barra y **mueve el cursor al campo**. El clic y `Ctrl+F` comparten
el mismo camino, así que el botón y la acción no pueden desincronizarse; Escape cierra la barra
y devuelve el foco a la lista.

La barra no se oculta con `set_visible(false)`: `GtkSearchBar` revela su contenido desde
`search-mode-enabled`, y esconder el widget lo sacaba del layout y el toggle no dibujaba nada.

## Paquetes

La barra lateral lista los paquetes con su nombre y cuántas descargas agrupan. Sobre el
seleccionado: **Pausar**, **Reanudar**, **Cancelar** y **Eliminar**, y además **Paquete
nuevo** y **Renombrar**, que piden el nombre antes de llamar al daemon. Eliminar un paquete
**nunca** borra archivos (`delete_file: false`), y las acciones colectivas omiten las tareas
cuyo estado no admite la operación.

Seleccionar un paquete **filtra la lista de descargas por ese paquete** (Fase 3); la primera
fila, «Todos los paquetes», quita el filtro. El detalle de una descarga permite moverla de
paquete con su selector (`package.assign`).

## Alta por tipos

El diálogo de alta pregunta el **tipo** (Fase 3): Automático, Archivo, Vídeo o audio,
Torrent o Galería. Un enlace magnet o un `.torrent` es siempre un torrent, diga lo que
diga el selector. Cada tipo llama a su método (`download.add`, `media.add`, `torrent.add`,
`gallery.add`) y solo muestra las filas que ese tipo usa: la galería es solo la URL, el
torrent no tiene nombre de archivo ni conexiones, y la programación vale para archivo y
vídeo. El inventario completo de métodos y su superficie está en
[`ipc-gui-inventory.md`](ipc-gui-inventory.md).

En el detalle de una tarea pausada, fallida o pendiente, **Conservar lo descargado**
(`download.keep`) cierra la tarea como completada con los bytes que ya están en disco.

## Debrid al agregar

Desde la Fase 4 la resolución es del **daemon**, no del diálogo: `download.add` resuelve el
enlace de hoster recorriendo las cuentas habilitadas por prioridad, así que la GUI, la CLI,
la extensión, el MCP, RSS y Click'n'Load desbloquean igual. Es transparente: sin cuentas,
con un hoster no resoluble o con el proveedor caído, el alta conserva el enlace original; el
parámetro `direct: true` salta el paso. El diálogo conserva su costura previa, que ahora es
redundante pero inocua (el daemon vuelve a intentarlo y cae al enlace ya resuelto).

## Torrents

En Preferencias, el grupo **Torrents** tiene el interruptor **Descarga secuencial**
(`torrent_sequential`): prioriza las primeras piezas de **cada** archivo del torrent (un
`FileStream` de librqbit mantenido abierto por archivo, con tope de 64), para poder
reproducir antes de que termine. Sin el interruptor, las piezas llegan en el orden que
ofrecen los pares. Con una interfaz VPN configurada, los sockets del torrent se atan a
ella (`bind_device_name`) y, si la interfaz cae, los torrents en curso se pausan.

En Preferencias, el proveedor se elige entre los cinco que el daemon acepta (RealDebrid,
AllDebrid, TorBox, Premiumize y MegaDebrid) y **Borrar token** elimina el token guardado
del proveedor elegido (`debrid.token.clear`) (Fase 3).

## VPN en el encabezado

Una píldora muestra el estado real de la interfaz configurada:

| Estado | Texto | Color |
| --- | --- | --- |
| `active` | `VPN activa (wg0)` | verde |
| `down` | `VPN caída (wg0)` | advertencia |
| `missing` | `VPN ausente (wg0)` | advertencia |
| `invalid` | `VPN mal configurada (wg0)` | error |
| sin configurar | *oculta* | — |

El estado lo calcula el **daemon** (`vpn.status`, con el mismo `ensure_up` que usa el kill
switch), no la ventana: si la ventana leyera el sistema por su cuenta podría mostrar “VPN
activa” mientras el daemon bloquea la descarga. Pulsar la píldora abre las preferencias.

## Control remoto

El diálogo muestra el estado del servidor, permite **Emparejar** y **Revocar**.

Al emparejar se muestra la URL de emparejamiento, el token **una sola vez** (con la advertencia
correspondiente) y un QR dibujado con el codificador Rust incluido: no hace falta `qrencode`.
Revocar invalida el token en el daemon y limpia la pantalla.

El botón **Generar código** acuña un código de emparejamiento por dispositivo
(`remote.pair.code`), y la sección **Dispositivos emparejados** lista los dispositivos de
`remote.devices` con su última actividad y un **Revocar** individual
(`remote.device.revoke`) (Fase 3).

Los campos son seleccionables y el atajo de copiado del sistema alcanza; no hay botón propio.

## Suscripciones RSS

El panel lista nombre, URL, destino y último sondeo, y ofrece **Comprobar ahora**, **Quitar** y
un formulario de alta con nombre, URL, filtro y destino. Si el último sondeo de un feed falló,
la fila muestra el error y cuándo pasó: el daemon lo guarda por feed (`last_error` en
`rss.feed.list`, esquema v12) en vez de perderlo al cerrar el panel (Fase 3).

El panel no descarga feeds: usa los métodos del daemon (`rss.feed.list`, `rss.feed.add`,
`rss.feed.remove`, `rss.check_now`), así que las reglas SSRF siguen en un solo lugar. Cuando una
comprobación falla, se muestra cuántos feeds no se pudieron leer y el código del error en vez
de una lista vacía.

Límites: no se edita una suscripción (hay que quitarla y recrearla) y la URL se valida en el
daemon, no en la ventana.
