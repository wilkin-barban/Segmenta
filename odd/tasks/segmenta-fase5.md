# Segmenta Fase 5 — clasificar, refrescar, medir y cerrar las deudas de archivos

Sexta fase del programa de mejora integral (tras la Fase 0, PR #1; la Fase 1, PR #2; la
Fase 2, PR #3; la Fase 3, PR #4; la Fase 4, PR #5; y los arreglos de CI y de la carrera
de certificados, PR #6 y #7). El alcance lo fijó Wilkin el 31/12/2026 aprobando el
paquete recomendado de la propuesta de alcance (`alcance-fase5.md`, preparada el mismo
día contra `main` en `6caed19`): ocho ítems —cuatro de fase (categorías, refresco de
enlace, estadísticas) y cuatro cierres de deuda del hito3 (edición de feeds RSS,
Papelera XDG, contraseñas MRU, selección de archivos de torrent con propiedad
estricta)—. Fuera, con su motivo en la propuesta: espejos verificados (A2) y
`segmenta torrent create` (B4c). En decisión aparte, no en esta fase: «reproducir
mientras descarga» (B4b), blocklists y trackers (T11), la señal de finalización
Debrid (T5) y la geolocalización (A5). El TLS sigue cerrado como seam (decisión de
Wilkin del 31/12/2026) y el DoH ya existe (hito1): ninguno de los dos es parte de
esta fase.

Convenciones de la fase, las del programa: un PR por ítem o bloque coherente, cada
uno con los gates completos en verde antes de mergear (`fmt`, `clippy` del
workspace, `test` del workspace y GUI bajo `xvfb-run`, en local y en CI: jobs
`gates`, `package` y `clean-install` ejecutados, ninguno en skipped); commits
atómicos de ≤400 líneas, Conventional Commits, sin atribución a IA; pruebas
herméticas (bases, sockets y secretos en directorios temporales, con la herramienta
de secretos falsa; la base real de Wilkin y su daemon no se tocan — su SHA-256 al
abrir la fase es `f7f50012…`, el mismo registrado al cerrar la Fase 4 —); y textos
de usuario siempre en los tres idiomas del catálogo (`en`, `es`, `pt-BR`), que el
compilador mantiene en paridad. Las migraciones de esquema son aditivas, con guarda
`has_column`, y cada PR que las trae sube `SCHEMA_VERSION` en un paso: el número que
le toca es el siguiente al de `main` en el momento de implementarlo.

## Ítem 1 — Categorías por tipo con carpeta propia (A1)

**Estado real verificado:** no existe clasificación alguna. El ajuste
`category_dirs` (mapa categoría→carpeta, `store.rs:503`) se persiste y se valida
pero **nada lo consume**, y la GUI lo pinta como una fila de solo lectura heredada
(`prefs.rs:58-77`) que el contrato de UI (SPEC-04) mandaba retirar. La decisión
histórica (SPEC-11) retiró las categorías porque «clasificar por extensión produce
carpetas sorpresa»: esta fase las reintroduce **opt-in y desactivadas por defecto**,
que es la forma de no repetir aquel problema — sin el interruptor encendido, el
comportamiento es byte a byte el de hoy —.

**Diseño:**
- Conjunto fijo de categorías (claves estables, las que se guardan en
  `category_dirs` y en la tarea): `video`, `audio`, `images`, `documents`,
  `programs`, `archives`, `other`.
- Clasificador en `segmenta-core` (función pura, con su tabla y sus tests):
  prioridad (1) clase ya conocida de la tarea —`media_kind` de vídeo/YouTube mapea
  a `video`/`audio`, las galerías a `images`—; (2) extensión del nombre final
  según la tabla de la ficha; (3) `Content-Type` cuando el alta lo conoce
  (`video/*`, `audio/*`, `image/*`, `application/pdf`, tipos de archivo
  comprimido); (4) `other`. La tabla de extensiones parte de la lista de captura
  ya existente en los ajustes y se reparte por categoría (vídeo: mp4, mkv, avi,
  mov, wmv, flv, webm, mpg, mpeg, m4v, 3gp, asf, rm, rmvb, ogv…; audio: mp3, flac,
  wav, ogg, oga, m4a, aac, wma, opus, aif, aiff…; imágenes: jpg, jpeg, png, gif,
  webp, bmp, svg, ico, tif, tiff, avif, heic…; documentos: pdf, epub, mobi, doc,
  docx, xls, xlsx, ppt, pptx, odt, txt, md, csv, rtf…; programas: exe, msi, dmg,
  pkg, deb, rpm, appimage, apk, jar, iso, img, bin…; archivos: zip, rar, 7z, tar,
  gz, bz2, xz, z, ace, arj, lzh, cab…).
- Ajuste nuevo `categories_enabled: bool` (defecto `false`). Resolución de destino
  en el alta (`download.add`, `torrent.add` y altas de medios/galería cuando
  resuelven desde ajustes): si el interruptor está apagado o el alta trae
  `destination_dir` explícito, manda lo de hoy; si está encendido, la categoría se
  clasifica y, **solo si `category_dirs` mapea esa categoría** a una carpeta, el
  destino es esa carpeta; sin mapeo, la carpeta por defecto, sin subcarpetas
  automáticas (esa es la mitad del «sin sorpresas»). Un alta puede forzar la
  categoría con el parámetro opcional `category` (se valida contra el conjunto).
- La categoría resuelta se persiste en la tarea (columna aditiva `category TEXT`,
  NULL cuando no aplica) y sale en `download.list`/`download.status`. Reclasificar
  o cambiar el mapeo **no mueve** archivos ya descargados: la categoría se decide
  en el alta y queda como dato de la tarea (las estadísticas del ítem 4 la usan).
- GUI: la fila heredada de solo lectura se sustituye por el editor real en la
  página de Carpetas de Preferencias: interruptor «Carpetas por categoría» y una
  fila por categoría con selector de carpeta del portal (el mismo patrón que la
  carpeta de descargas) y opción de quitar el mapeo. Textos en los tres idiomas.

**Pruebas:** tabla del clasificador en core (extensión, MIME, clase conocida,
desconocida, mayúsculas); integración contra el daemon: con el interruptor
apagado el destino es el de siempre; encendido y con mapeo, un `.mkv` cae en la
carpeta de `video` y un `.pdf` sin mapeo en la general; `destination_dir`
explícito gana al mapeo; la categoría queda persistida y visible en el listado;
GUI: la página pinta el editor y guarda interruptor y mapeos.

## Ítem 2 — Refresco de enlace caducado (A3)

**Estado real verificado:** no existe. Y hay un agujero previo que lo explica: la
resolución Debrid automática de la Fase 4 guarda en la tarea **solo el enlace
resuelto** (firmado, caducable) y descarta el enlace original del hoster — sin el
original no hay nada que re-resolver —. En el motor, la caducidad se presenta como
`410`/`404` (fallo `ERR_RESOURCE_GONE`, código 1022) o como `403` (pausa
`ERR_AUTH_REQUIRED`, código 1023, pensado para credenciales).

**Diseño:**
- Procedencia: `download.add` persiste el enlace previo a la resolución en la
  columna aditiva `source_url TEXT` cuando la resolución lo cambió (NULL en
  altas directas o con `direct: true`). Columna aditiva `refresh_count INTEGER
  NOT NULL DEFAULT 0`.
- Refresco (función única del daemon, la usan el camino automático y el RPC):
  si la tarea tiene `source_url`, se re-resuelve con `debrid_resolve` (el camino
  centralizado de la Fase 4); si vuelve un `https` **distinto** del actual, se
  sustituye `url`, se limpia `final_url` y se deja intacto todo lo demás —
  segmentos, `downloaded_bytes`, `etag`/`last_modified` guardados —: al
  rearrancar, el motor re-sondea y decide reanudar o reiniciar con su lógica de
  validadores de siempre (la misma en la que se apoya la reparación de ZIP), así
  que un enlace nuevo del mismo archivo conserva lo bajado y uno de un archivo
  distinto no mezcla bytes. Si no hay `source_url`, se intenta la vía genérica:
  seguir la cadena de redirecciones del enlace actual por si el host entrega un
  enlace firmado nuevo desde el estable; solo se sustituye si el destino final
  difiere. Si ninguna vía produce un enlace nuevo: error tipado
  `ERR_REFRESH_UNCHANGED` (código nuevo, el siguiente libre de la serie 10xx) y
  la tarea queda como estaba.
- Automático: cuando una descarga directa **falla** con `ERR_RESOURCE_GONE`
  (1022) y tiene `source_url`, el daemon intenta **un** refresco antes de darla
  por fallada en firme: si el refresco cambia el enlace, la tarea vuelve a
  `pending` (con `refresh_count` +1) y el scheduler la retoma; el tope es 3
  refrescos automáticos por tarea. El `403` (1023) **no** dispara el camino
  automático: su significado contractual es «revisa tus credenciales» y
  refrescar en bucle contra un host que pide login sería ruido; para ese caso
  queda la acción manual, visible también en tareas pausadas con ese error
  cuando tienen `source_url`.
- Manual: RPC nuevo `download.refresh` `{task_id}` sobre tareas fallidas o
  pausadas, con la misma función; la GUI gana la acción «Refrescar enlace» en el
  menú de la tarea cuando está fallida o pausada (habilitada siempre en esos
  estados; el daemon responde el error tipado si no hay nada refrescable).
  Textos en los tres idiomas. El método entra en el inventario IPC.

**Pruebas:** con el proveedor Debrid falso del arnés hermético: una tarea
resuelta cuyo enlace «caduca» (el servidor de prueba responde 410 al enlace
viejo y sirve el archivo desde el nuevo) termina completando tras el refresco
automático, conservando los bytes ya descargados; el refresco devuelve el mismo
enlace → `ERR_REFRESH_UNCHANGED` y la tarea sigue fallida; sin `source_url`, la
vía de redirecciones sustituye solo si el destino cambia; el tope de 3 se
respeta; RPC manual sobre una tarea en curso → error de parámetros/estado.

## Ítem 4 — Estadísticas locales (A4)

**Estado real verificado:** no existe ni la agregación ni la pantalla. El
histórico sí está: la tabla `downloads` guarda estado, tipo, categoría (con el
ítem 1), tamaños, `created_at` y `completed_at`, así que es agregar y presentar.

**Diseño:**
- RPC nuevo `stats.summary` (sin parámetros), calculado en el daemon con SQL de
  agregación sobre `downloads`, todo local y sin red. Respuesta:
  `totals` {descargas, completadas, fallidas, canceladas, bytes_descargados
  (suma de `downloaded_bytes` de las completadas, con `total_bytes` cuando
  exista), bytes_en_disco? no: solo lo anterior}, `by_status`, `by_type`
  (`download_type`), `by_category` (NULL cuenta como `none`) y `last_30_days`:
  cubos diarios por `date(completed_at)` con completadas y bytes de los últimos
  30 días. Qué se cuenta queda así fijado: los bytes son los del payload
  completado; los fallos y cancelaciones cuentan como tareas, no como bytes.
- GUI: panel propio `stats_panel.rs`, modelado sobre el panel RSS (diálogo
  independiente que se abre desde el menú principal, sin tocar la navegación de
  la ventana), con las cifras totales y las tablas por tipo y por categoría, y
  la serie de 30 días en texto/tabular (sin gráfica nueva: la fase no estrena
  widgets). Textos en los tres idiomas. El método entra en el inventario IPC.

**Pruebas:** integración contra el daemon con una base sembrada en el arnés
(fechas fijas): los totales, los grupos y los cubos cuadran al byte y al conteo;
base vacía → todo ceros sin error; GUI: el panel pinta las cifras que devuelve
el RPC (cliente falso o daemon de prueba, según el patrón de `rss_panel`).

## Ítem 5 — Edición de feeds RSS en la GUI (B6, cierra T13)

**Estado real verificado:** el daemon tiene `rss.feed.list/add/remove` y
`rss.check_now`, pero **ningún update**: editar hoy es borrar y recrear (y perder
el historial de vistos). La GUI (`rss_panel.rs`) no tiene nada de edición.

**Diseño:**
- RPC nuevo `rss.feed.update` `{feed_id, name, url, filter, destination,
  interval_minutes}`: actualización completa de los campos editables con **la
  misma validación del alta** (URL válida http/https, expresión regular que
  compila, destino absoluto, intervalo dentro de los límites del alta), sobre la
  fila existente: se conservan `id`, `last_checked_at`, `last_error*` y la tabla
  `rss_seen_items` (editar no reimporta lo ya visto). Feed desconocido → el mismo
  error de parámetros que usa `rss.feed.remove`. El método entra en el
  inventario IPC.
- GUI: cada feed del panel gana la acción de editar, que abre el mismo
  formulario del alta precargado con los valores actuales; guardar llama a
  `rss.feed.update` y la lista se repinta. Textos en los tres idiomas.

**Pruebas:** integración: editar cambia los campos, conserva id e historial de
vistos (un item ya visto no se reimporta tras la edición), y cada validación del
alta rechaza igual en la edición; GUI: el formulario se abre precargado y guarda.

## Ítems 6+7 — Extracción: Papelera XDG y contraseñas MRU (B2+B1, cierran T9 y T8)

**Estado real verificado:** el ajuste `extract_remove_source` existe y se honra,
pero el original se borra **definitivo** con `remove_file`
(`extract.rs:295`), y la contraseña de extracción es **una sola**, leída de la
variable de entorno `SEGMENTA_EXTRACT_PASSWORD` en tres sitios
(`extract.rs:416`, `manager.rs:3859` y `:3905`): si no abre, la extracción
falla y punto. La S5 del hito3 fijó el destino de ambas cosas: lista MRU en el
keyring con diálogo cuando ninguna abre, y el original a la **Papelera XDG**
(`gio trash` / `org.freedesktop.FileManager1`), no a un borrado.

**Diseño (Papelera, ítem 6):**
- Módulo nuevo `trash.rs` en el daemon: `move_to_trash(path)` ejecuta
  `gio trash -- <path>` (la ruta que nombra la S5) y devuelve la ruta en la
  papelera o un error. El binario se resuelve por la variable de entorno
  `SEGMENTA_TRASH_BIN` si existe (en pruebas, un script falso que registra sus
  argumentos y mueve a un directorio «papelera» simulado) y si no, `gio` en el
  `PATH`. Si el comando no existe o falla, el original **se queda donde está** y
  el resultado de la extracción lo dice en su mensaje: jamás se cae a
  `remove_file` como respaldo silencioso (es el riesgo n.º 1 de la ficha del
  hito3: borrar en vez de mover es irreversible).
- `extract()` deja de borrar: la extracción publica y devuelve; quien decide el
  destino del original es el daemon, que con `extract_remove_source` activo
  manda el original a la papelera tras una extracción con éxito (y solo tras el
  éxito: un archivo corrupto o rechazado no se toca, como hoy). La política de
  carpeta queda explícita y escrita aquí y en el texto del ajuste: el contenido
  se extrae **junto al archivo**, y el original sale solo si el ajuste está
  activo, y sale a la papelera. El texto del ajuste en Preferencias pasa a
  decir «a la papelera» en los tres idiomas.
- Pruebas: con el binario falso, el original acaba en la papelera simulada y el
  argv registrado es el esperado (doble prueba de la ficha: comando simulado +
  aserción sobre el destino); con el binario fallando, el original queda intacto
  y el mensaje lo dice; sin el ajuste, ni se intenta.

**Diseño (contraseñas MRU, ítem 7):**
- La lista vive en el almacén de secretos (el mismo `SecretStore` de Debrid y
  los inicios de sesión, con su herramienta falsa en pruebas) bajo el alias
  `extract/passwords`: un JSON con las contraseñas, la más reciente primero,
  sin duplicados, tope 10. Nunca en la base, nunca en logs, nunca en respuestas
  RPC (las contraseñas no salen del daemon; el RPC de abajo solo recibe).
- Candidatas, en orden: la variable de entorno (compatibilidad, no se guarda),
  luego la lista MRU. Las tres lecturas de la variable se unifican: las
  contraseñas entran a `check_archive`/`extract` **como parámetro** desde el
  manager (la lectura interna de `extract.rs` desaparece), y ambas funciones
  prueban las candidatas en orden hasta que una abre. Persistencia, la regla de
  la S5: una candidata que ya estaba en la MRU y funciona se **reordena** al
  frente; una contraseña nueva solo entra en la lista cuando la introduce el
  usuario por el diálogo y **funcionó**; la de la variable de entorno nunca se
  persiste.
- Si ninguna candidata abre un archivo cifrado, la extracción queda **en
  espera de contraseña**: la tarea conserva su estado de completada y el
  postproceso registra la espera en la columna aditiva `password_required`
  (booleano, defecto falso), que sale en `download.list`/`download.status`.
  RPC nuevo `download.extract_password` `{task_id, password}`: prueba esa
  contraseña contra el archivo (verificación y extracción con la misma rutina
  del postproceso, solo el paso de extracción); si abre, extrae, la guarda al
  frente de la MRU, limpia la marca y aplica la política del original (ítem 6);
  si no abre, error tipado `ERR_EXTRACT_PASSWORD` y la marca sigue. El método
  entra en el inventario IPC.
- GUI: las tareas con `password_required` muestran la acción «Contraseña de
  extracción…», que abre un diálogo con un campo de contraseña (oculto, como el
  de los inicios de sesión); al aceptar llama al RPC y la lista se repinta; el
  error del daemon se muestra en el diálogo. Textos en los tres idiomas.

**Pruebas:** MRU: orden, deduplicación, tope y reordenación al acertar, contra
el almacén falso; extracción con ZIP cifrado de prueba: abre la segunda
candidata y queda primera; ninguna abre → marca puesta y archivo intacto; RPC
con la buena → extrae, guarda y limpia la marca; RPC con una mala → error
tipado y marca intacta; y la suite de extracción existente sigue verde con la
nueva política de borrado (los tests que afirmaban el borrado se reescriben a
la papelera simulada).

## Ítems 8+9 — Torrents: selección de archivos y propiedad estricta (B3+B4a, cierran T10 y la propiedad de T12)

**Estado real verificado:** el probe devuelve el árbol con tamaños y el alta ya
acepta y persiste `files[].selected` (`torrent_file_specs` lo lee y
`torrent_files.selected` existe), pero **nada lo produce ni lo honra**: la GUI
no pinta selección, y el runner arranca librqbit con `overwrite: true` fijo
(`torrent.rs:290`) sin `only_files`, así que se descarga todo y se pisa lo que
haya en el destino, sea o no de Segmenta.

**Diseño:**
- `torrent.probe` acepta `destination_dir` opcional (defecto: el de ajustes) y
  cada entrada de `files[]` gana `exists` (¿hay algo en la ruta destino que le
  corresponde?) y `owned` (¿esa ruta es de una tarea ya registrada?). Propiedad,
  definición exacta: existe una fila en `torrent_files` con la misma ruta
  relativa cuya tarea tiene por carpeta destino la del probe (la carpeta de una
  tarea torrent es la madre de su `final_path`). La respuesta gana además
  `collisions`: las rutas de los archivos que existen y **no** son propios.
- `torrent.add` honra la selección de punta a punta: persiste lo que ya persiste
  y pasa al runner los índices seleccionados como `only_files` de librqbit
  cuando la selección es un subconjunto estricto (todo seleccionado = sin
  `only_files`, como hoy); el `total_bytes` de la tarea es la suma de los
  seleccionados. Y aplica la **propiedad estricta**: antes de insertar, para
  cada archivo seleccionado cuya ruta exista y no sea propia, si el alta no
  trae `overwrite_foreign: true` (parámetro nuevo, defecto falso), el alta
  entera se rechaza con el error tipado `ERR_FILE_COLLISION` (código nuevo)
  cuyo mensaje lista las rutas en conflicto (hasta 5 y el conteo). Con la
  confirmación, el alta procede y librqbit conserva su `overwrite: true` (los
  archivos propios lo necesitan para reanudar). Los magnets no tienen lista en
  el alta: quedan fuera de ambos mecanismos, como hoy.
- El aviso protege a **todos** los clientes (GUI, CLI, MCP, RSS añaden por el
  mismo `torrent.add`): un alta automática que antes pisaba en silencio ahora
  falla con el motivo, que es exactamente la regla aprobada.
- GUI (`add_dialog.rs`): tras el probe de un `.torrent`, el árbol se pinta con
  casillas (todas marcadas por defecto), tamaño por archivo y aviso en los que
  existen y no son propios; lo desmarcado viaja en `files[]` con
  `selected: false`. Si al aceptar hay colisiones entre los seleccionados, un
  diálogo de confirmación las lista y solo con la confirmación del usuario se
  repite el alta con `overwrite_foreign: true`. Textos en los tres idiomas.

**Pruebas:** integración: el probe marca `exists`/`owned` contra un destino
sembrado (archivo ajeno, archivo de una tarea previa); el alta con selección
parcial persiste los `selected` y el runner recibe solo los índices pedidos
(verificable por los archivos que el motor crea con el servidor de prueba de
torrents existente, o por el contrato persistido si el arnés no llega al motor);
alta con colisión ajena sin confirmación → `ERR_FILE_COLLISION` y ni tarea ni
archivos tocados; con `overwrite_foreign: true` → alta normal; GUI: el árbol
pinta casillas y avisos, y la confirmación aparece solo con colisiones.

## Orden de los PR

1. Esta ficha (documentación).
2. Ítem 5 — RSS: edición de feeds (daemon + GUI).
3. Ítems 6+7 — Extracción: papelera y contraseñas MRU (daemon + GUI).
4. Ítems 8+9 — Torrents: selección y propiedad estricta (daemon + GUI).
5. Ítem 1 — Categorías (core + daemon + GUI).
6. Ítem 4 — Estadísticas (daemon + GUI).
7. Ítem 2 — Refresco de enlace (daemon + GUI).
8. Cierre: nota de cierre en esta ficha y entrada en la ficha del hito3
   (T8, T9, T10 y T13 cerradas; de T12 queda parcial: propiedad estricta
   cerrada, «reproducir mientras descarga» y `torrent create` siguen fuera).

## Criterios de cierre de la fase

- Los ocho ítems integrados en `main`, cada uno con su PR mergeado y su CI en
  verde terminal antes del merge; el run final de `main` completo en success
  (los tres jobs ejecutados) sobre el HEAD final.
- La suite local completa en verde sobre el HEAD final, con la base real de
  Wilkin intacta (hash comprobado) y su daemon real sin tocar.
- Esta ficha con su nota de cierre: qué se integró, con qué PR, y qué quedó
  fuera y por qué.
- Sin CHANGELOG ni release: eso es la Fase 6.

## Nota de cierre (31/12/2026 — fase integrada)

Los ocho ítems están integrados en `main`, cada uno con su PR mergeado tras un CI
completo en verde (los tres jobs ejecutados en cada PR):

| Ítem | PR | Merge |
|---|---|---|
| Ficha de la fase | #8 | `746a296` |
| 5 — Edición de feeds RSS (cierra T13) | #9 | `47ffa01` |
| 6+7 — Papelera XDG y contraseñas MRU (cierran T9 y T8) | #10 | `d3a7f82` |
| 8+9 — Selección de archivos y propiedad estricta (cierran T10 y la propiedad de T12) | #11 | `4321a0a` |
| 1 — Categorías por tipo con carpeta propia | #12 | `a5f6d6a` |
| 4 — Estadísticas locales | #13 | `a0aa111` |
| 2 — Refresco de enlace caducado | #14 | `91f9ac9` |

Migraciones aditivas de la fase: `SCHEMA_VERSION` 12 → **15** (v13
`password_required`, v14 `category`, v15 `source_url` + `refresh_count`).
Errores tipados nuevos: `ERR_EXTRACT_PASSWORD` (1087), `ERR_FILE_COLLISION`
(1088) y `ERR_REFRESH_UNCHANGED` (1089); métodos IPC nuevos: `rss.feed.update`,
`download.extract_password`, `stats.summary` y `download.refresh`, todos en el
inventario.

**Evidencia final:** la suite local completa sobre el árbol final —idéntico al de
`main` tras el último merge, comprobado por hash de árbol—: workspace **839
pasados / 0 fallos** y GUI bajo Xvfb **151 pasados / 0 fallos**; el run final de
`main` (53085337229, sobre `91f9ac9`) completo en **success** (`gates` ✓,
`package` ✓, `clean-install` ✓). La base real de Wilkin quedó intacta (SHA-256
`f7f50012…` antes y después de toda la fase) y su daemon real no se tocó.

**Decisiones tomadas al implementar que conviene conocer:**

1. **RSS: el alta se endureció para igualar a la edición.** La ficha pedía «la
   misma validación del alta», pero el alta clampaba el intervalo en silencio y
   no validaba el filtro; ahora alta y edición rechazan con error de parámetros
   lo fuera de rango o inutilizable (intervalo 5–1440, filtro con alternativas
   válidas, URL http/https, destino absoluto). Es un cambio de comportamiento
   de `rss.feed.add`, documentado en el PR #9.
2. **Hallazgo real arreglado de paso (PR #10):** `unzip` recibía
   `-P<password>` tras el `-d` y lo trataba como patrón de fichero: la
   extracción de ZIP cifrados por la vía `unzip` **nunca abría** (exit 11). La
   contraseña va ahora con las opciones, antes del archivo, en `unzip` y `7z`.
3. **`extract_remove_source` no tiene fila en Preferencias** en la GUI actual:
   no había texto de ajuste que reescribir ahí; la redacción «a la papelera,
   nunca borrado» vive en la documentación del ajuste
   (`docs/mcp-and-automation.md`).
4. **Categorías:** las claves heredadas de `category_dirs` no se validan contra
   el conjunto fijo (una clave desconocida nunca coincide y ningún
   `settings.update` ajeno puede empezar a fallar por un mapa antiguo); la
   validación estricta vive en el parámetro `category` de las altas. Con
   `destination_dir` explícito y el interruptor encendido, la categoría sí
   queda registrada en la tarea: lo que gana el destino explícito es la carpeta.
5. **Refresco, límite de verificación declarado:** el completado extremo a
   extremo tras el refresco está probado en la vía genérica de redirecciones
   (reanuda desde el byte 100 000 y el contenido final cuadra byte a byte). En
   la vía Debrid está probado hasta la sustitución (parcial real → 410 → tarea
   `pending` con enlace nuevo, `refresh_count` 1 y bytes/segmentos intactos),
   porque los enlaces Debrid son `https` por contrato y el motor verifica TLS
   contra las raíces públicas: ningún servidor local hermético puede servirlos.
   Es el mismo tipo de límite que el «sin proveedor real» de fases anteriores.
6. **Torrents:** `only_files` se verificó por el contrato (unitarios sobre la
   construcción de `AddTorrentOptions` y persistencia vía `torrent.status`), no
   con una descarga real con selección parcial contra pares: el arnés de
   torrents no llega al motor con altas reales.

**Intermitente detectado (fuera del alcance, decisión pendiente):** el test
`editing_a_feed_changes_its_fields_and_keeps_its_seen_history` (del PR #9)
falló una vez en el run de `main` tras el PR #12 (53068699580) con un
`PARSE_ERROR` del daemon —el marco de la petición llegó empalmado: `invalid
type: string ","`— y una vez en local bajo carga extrema de la máquina durante
el frente de torrents; pasó en los CI de los PR #9, #13 y #14, en los runs de
`main` tras el #13 y el final, y en toda repetición aislada (7/7). La firma
apunta a una carrera de empalme de marcos en el camino test/IPC, sin
diagnosticar. Queda registrado como se registró el flake de `remote.rs` en el
PR #6 —que resultó ser un defecto real de producción—: si reaparece, merece su
frente de diagnóstico propio. Relacionado y solo local: el test de capturas de
la GUI (`screenshots_are_written_for_both_themes`) falla en esta máquina bajo
carga, idéntico sobre `main` sin tocar (comprobado dos veces); en CI pasa. Es
de entorno, no de esta fase.

**Lo que quedó fuera, como se aprobó:** espejos verificados (A2) y
`segmenta torrent create` (B4c), excluidos; «reproducir mientras descarga»
(B4b), blocklists y trackers (T11), la señal de finalización Debrid (T5) y la
geolocalización (A5), en decisión aparte. Sin CHANGELOG ni release: la Fase 6
(0.8.0) queda intacta como siguiente paso del programa.
