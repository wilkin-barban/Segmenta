# Segmenta Fase 4 — cerrar lo que quedó a medio camino de la paridad

Quinta fase del programa de mejora integral (tras la Fase 0, PR #1; la Fase 1, PR #2; la
Fase 2, PR #3; y la Fase 3, PR #4). El estudio de partida listó los ejes de la paridad con
Mister Download Manager (SPEC-013) que quedaron cerrados como «seam», sin superficie o con
limitaciones declaradas. Esta fase los verifica **uno a uno contra el código actual**
antes de tocar nada —el estudio ya había quedado desactualizado en un punto en la Fase 0,
y aquí vuelve a pasar en dos ejes— y deja cada uno en «funcionando y probado» o en
«excepción justificada con el motivo exacto».

## Eje 1 — Suplantación TLS / anti-bot: excepción justificada, cerrada como seam

**Estado real verificado:** el seam es exactamente el documentado en
`docs/tls-impersonation-evaluation.md`: `TlsProfile` (`standard`/`chrome`) en
`segmenta-core::probe`, y un build sin la feature rechaza `chrome` **al guardar el
ajuste** (`settings.update`), con el error que nombra la feature faltante. No hay
fallback silencioso ni huella fingida en ningún camino.

**Resolución de la fase:** se cierra como excepción justificada, y la evaluación gana su
sección de cierre con el motivo: la suplantación real exige sumar BoringSSL (vía
`rquest`) como dependencia opcional —una cadena de compilación nueva (CMake/clang)—
que el propio módulo 7 de SPEC-013 quiso opcional y la evaluación dejó «a decisión del
dueño del proyecto». Esa autorización no se ha dado, así que no se fuerza. El producto
no deja el seam mudo: dice la verdad en el momento exacto (al guardar el ajuste), que es
lo que el plan de la fase pedía para el caso «no». La activación automática ante desafíos
de Cloudflare sigue sin implementarse por la misma razón: sin la feature compilada no
hay nada que activar. Si el dueño autoriza la dependencia, la ruta prevista sigue
siendo la de la evaluación y este cierre se reabre.

**DoH y geolocalización** (ejes 8 y 13 de SPEC-013): siguen fuera, «hasta decisión
explícita», sin tocar, como ya estaban.

## Eje 2 — Debrid: la resolución automática ahora vive en el daemon

**Estado real verificado:** a medias, y no donde decía el estudio. Los cinco adaptadores
y la resolución centralizada por cuentas (`manager::debrid_resolve`, hito3 T4) existían,
pero solo respondían al RPC `debrid.resolve`, y el único cliente que lo llamaba solo era
el diálogo de alta de la GUI. CLI, extensión, MCP, RSS y Click'n'Load añadían el enlace
crudo: la «resolución centralizada en un solo punto» de la S2 del hito3 no se cumplía.

**Lo cerrado:** `download.add` —el único punto por el que añaden todos los clientes—
resuelve ahora el enlace en el daemon antes de crear la tarea, recorriendo las cuentas
habilitadas por prioridad. Es transparente, como la costura de la GUI a la que sustituye:
sin cuentas, con un hoster que ningún proveedor desbloquea o con el proveedor caído, el
alta conserva el enlace original y no falla; una respuesta que no sea `https` se
descarta. El parámetro nuevo `direct: true` salta el paso por completo (la S2 lo pedía
para `download.add` y el parámetro no existía). `import_cnl2` pasa a `async` para poder
esperar la resolución. La costura de la GUI queda, redundante pero inocua.

**Pruebas:** con proveedor falso inyectado (`with_debrid_http`, el arnés hermético del
hito3): `download.add` guarda la URL resuelta sin que nadie la pida, con `direct: true`
el proveedor recibe **cero** llamadas, y con el proveedor fallando el alta conserva el
enlace original. **No verificado:** ningún proveedor real —no hay credenciales y no se
pidieron—; lo que se prueba es la costura completa con respuestas canónicas, igual que
en el hito3.

## Eje 3 — Torrent secuencial: de un archivo a todo el payload, y con interruptor

**Estado real verificado:** parcial. El ajuste `torrent_sequential` mantenía abierto un
único `FileStream` sobre el archivo 0: en un torrent multifichero, solo el primer
archivo ganaba prioridad de cabeza. Y el ajuste no tenía ningún control en la GUI (la
Fase 3 lo dejó clasificado; no le dio pantalla).

**Lo cerrado:** librqbit 9.1 no expone un interruptor secuencial de torrent completo;
el `FileStream` es el único mecanismo público de prioridad. Ahora se mantiene abierto
**un stream por archivo** (tope de 64, para que un torrent con miles de archivos no
convierta la pista de prioridad en un problema de recursos) durante toda la tarea, de
modo que el modo secuencial cubre el payload entero. El ajuste gana su interruptor en
Preferencias (grupo Torrents, con la explicación en es/en/pt_BR).

**Sigue abierto** (hito3 T12, parcial): la acción «Reproducir mientras descarga»
(`xdg-open` sobre el archivo en curso), la propiedad estricta de archivos y
`segmenta torrent create`. Quedan registrados en la ficha del hito3.

## Eje 4 — RSS: los feeds ya mueven torrents (hito3 T13, parcial)

**Estado real verificado:** el parser descartaba todo enlace que no fuera HTTP —un
`magnet:` ni siquiera llegaba a item— y el importador mandaba cada item a
`download.add`. Un feed de torrents no importaba nada, en silencio.

**Lo cerrado:** el parser acepta magnets y el `<enclosure>` de un `.torrent` gana al
enlace de la página del item (la forma habitual de los feeds de releases: la página en
`<link>`, el payload en el enclosure); un enclosure que no es torrent no sustituye al
enlace. El importador enruta cada item torrent a `torrent.add` con el **mismo filtro y
la misma deduplicación por GUID** que un enlace directo, al destino del feed. Pruebas:
parser (magnet, `.torrent` con query, enclosure) y una integración con daemon real
donde un feed mixto crea una tarea `magnet` y una directa, y el segundo sondeo no
duplica ninguna.

**Sigue abierto de T13:** solo la **edición de feeds** en `rss_panel.rs` (el
`last_error` persistido ya lo cerró la Fase 3).

## Eje 5 — Torrents con VPN: el estudio estaba desactualizado; ya estaba corregido

**Estado real verificado:** el bloqueo que el estudio describía («con VPN los torrents
quedan bloqueados») ya no existe en el código. `torrent::session_options` ata la sesión
de librqbit a la interfaz con `bind_device_name` —que según la documentación de
librqbit cubre DHT, UDP/TCP de pares, trackers y LSD con `SO_BINDTODEVICE`—, desactiva
LSD y el listener bajo túnel, y el daemon **pausa los torrents en curso si la interfaz
cae** (`pause_torrents_if_vpn_down`), porque el atado no cierra una conexión abierta
antes de la caída. Los subprocesos salen por el relay loopback atado a la interfaz.

**Lo que hace la fase:** no reescribir lo que ya funciona. Se corrige el documento de
paridad (`docs/mdm-parity-architecture.md`), que seguía afirmando el rechazo antiguo
(`ERR_VPN_TORRENT_UNSUPPORTED`) en su «estado actual», y se deja la explicación técnica
correcta en ese documento y en `docs/gui-controls.md`. **Límite declarado:** la sesión
de librqbit es un `OnceCell` por proceso: cambiar `vpn_interface` con torrents ya
creados no reata la sesión existente; el ajuste nuevo se aplica a las sesiones
creadas después (en la práctica, al reiniciar el daemon). No se ha verificado con una
VPN real levantada en esta máquina; la cobertura es la suite `vpn.rs` existente más la
lectura del contrato de librqbit.

## Eje 6 — Tareas abiertas del hito3: estado de cada una

El hito3 quedó con T1–T7 cerradas y **T8–T14 abiertas**. Revisadas una a una (el
detalle queda en la entrada L16 de su ficha):

| Tarea | Estado tras la Fase 4 |
|---|---|
| T8 — Contraseñas MRU y diálogo (S5) | Abierta, sin tocar: es la unidad de extracción, no un eje de paridad de esta fase. |
| T9 — Política de carpeta y Papelera XDG (S5) | Abierta, sin tocar, por el mismo motivo que T8. |
| T10 — Árbol de archivos en probe/alta | Parcial: el probe devuelve el árbol con tamaños; faltan la selección en la GUI y el aviso de colisiones. |
| T11 — Blocklists y trackers públicos | Abierta, sin tocar: función nueva con superficie de seguridad propia (descarga periódica de listas); unidad propia. |
| T12 — Propiedad, «reproducir mientras descarga», `torrent create` | Parcial: el secuencial cubre ahora todos los archivos y tiene interruptor; faltan la acción de reproducir, la propiedad estricta y el subcomando. |
| T13 — RSS torrent, edición de feeds, `last_error` | Parcial: torrents (Fase 4) y `last_error` (Fase 3) cerrados; falta solo la edición de feeds en la GUI. |
| T14 — Cierre y release | Es la Fase 6 del programa (release 0.8.0). |

Y el límite declarado de **T5** (trabajos remotos de Debrid): la cancelación explícita
del polling existe (el runner honra el `Canceller`, con vencimiento de 6 h y tope de
iteraciones), pero el borrado del trabajo remoto sigue desactivado a propósito: el
callback de finalización local responde «no confirmado» porque aún no hay seguimiento
real de la finalización de esas descargas, y borrar antes de tiempo dejaría al usuario
sin los archivos y sin la fuente. Habilitarlo exige esa señal, no un gate que siempre
diga sí.

## Verificación

- Suite en la PC antes del PR: fmt ✔ · clippy ✔ · workspace **781 pasadas / 0 fallos**
  · GUI bajo Xvfb **143/143** · extensión **186/186**. (La primera pasada de la suite
  falló por entorno, no por código: `/tmp` es un tmpfs de 3,5 G al 80 % y rustc se quedó
  sin cuota escribiendo temporales; la pasada válida corre con `TMPDIR` en disco.)
  Aislamiento intacto: la base real de Wilkin byte a byte idéntica (SHA-256
  `f7f50012…`) tras la suite, con el daemon real (pid 1128710) vivo y sin tocar, y el
  checkout principal limpio en su sitio.
- Sin merge: el PR queda a la puerta de Wilkin, como en las fases anteriores.
