# Inventario IPC ↔ GUI

Contrato vivo de la Fase 3: cada método que el daemon despacha por IPC está
clasificado aquí, y el test `crates/segmenta-daemon/tests/ipc_inventory.rs`
comprueba las dos direcciones —un método nuevo sin clasificar rompe la suite, y
un método clasificado como `gui` que no aparezca en las fuentes de la GUI
también—.

- `gui`: la capacidad tiene pantalla o control en la aplicación.
- `exception`: la capacidad es deliberadamente solo API/CLI, con el motivo
  escrito. Una excepción sin motivo no pasa la comprobación.

Antes de la Fase 3 había 24 capacidades sin ninguna superficie en la GUI. La
fase les dio pantalla a 10 (alta de vídeo, torrent y galería; filtro y gestión
completa de paquetes; error RSS persistente por feed; dispositivos remotos;
borrar el token de Debrid y sus cinco proveedores; conservar lo descargado;
código de emparejamiento por dispositivo) y documentó las 15 restantes como
excepciones justificadas.

| Método | Clase | Dónde está / por qué no |
| --- | --- | --- |
| `archive.check` | exception | Diagnóstico por API de un archivo suelto; el postproceso automático al completar es la vía de uso y su resultado se ve en la tarea. |
| `archive.repair` | exception | Reparación por API de un archivo suelto; la GUI muestra el estado de postproceso de cada descarga, no repara archivos ajenos a la lista. |
| `debrid.account.add` | exception | Multicuenta del hito3: capacidad del daemon con resolución centralizada; la GUI cubre el flujo de un proveedor con token en Preferencias. |
| `debrid.account.remove` | exception | Multicuenta del hito3: capacidad del daemon; la GUI cubre el flujo de un proveedor con token en Preferencias. |
| `debrid.accounts` | exception | Multicuenta del hito3: capacidad del daemon; la GUI cubre el flujo de un proveedor con token en Preferencias. |
| `debrid.resolve` | gui | Diálogo de alta: costura Debrid que resuelve el enlace antes de añadir. |
| `debrid.status` | gui | Diálogo de alta y Preferencias: si hay proveedor y token, el alta pasa por Debrid. |
| `debrid.token.clear` | gui | Preferencias → Red → Debrid: «Borrar token» (Fase 3). |
| `debrid.token.set` | gui | Preferencias → Red → Debrid: campo de token del proveedor elegido. |
| `download.add` | gui | Diálogo de alta, tipo Archivo. |
| `download.cancel` | gui | Detalle de la tarea y acciones de la lista. |
| `download.clean_completed` | gui | Menú: «Limpiar completadas», con su informe. |
| `download.delete` | gui | Detalle de la tarea y acciones de la lista. |
| `download.delete_many` | gui | Modo de selección múltiple de la lista. |
| `download.keep` | gui | Detalle de la tarea: «Conservar lo descargado» (Fase 3). |
| `download.extract_password` | gui | Detalle de la tarea: «Contraseña de extracción…» con su diálogo (Fase 5, ítem 7). |
| `download.list` | gui | La lista principal de descargas. |
| `download.pause` | gui | Detalle de la tarea y acciones de la lista. |
| `download.resume` | gui | Detalle de la tarea y acciones de la lista. |
| `download.refresh` | gui | Detalle de la tarea: «Refrescar enlace» cuando está fallida o pausada (Fase 5, ítem 2). |
| `download.status` | gui | Detalle de la tarea: sondeo de estado y segmentos. |
| `extension.open` | gui | Preferencias → Navegadores: abrir la página de extensiones. |
| `extension.prepare` | gui | Preferencias → Navegadores: preparar la extensión por navegador. |
| `extension.status` | gui | Preferencias → Navegadores: estado por navegador. |
| `gallery.add` | gui | Diálogo de alta, tipo Galería (Fase 3). |
| `gallery.status` | exception | El estado de una tarea de galería es el de su descarga: la GUI usa la vista unificada `download.list`/`download.status`. |
| `grabber.preview` | gui | Grabber: vista previa de enlaces pegados. |
| `media.add` | gui | Diálogo de alta, tipo Vídeo o audio (Fase 3). |
| `media.probe` | exception | El sondeo ocurre dentro de `media.add` al dar de alta; el sondeo suelto es una comprobación previa de CLI/API. |
| `media.status` | exception | El estado de una tarea de vídeo es el de su descarga: la GUI usa la vista unificada `download.list`/`download.status`. |
| `package.assign` | gui | Detalle de la tarea: selector de paquete (Fase 3). |
| `package.cancel` | gui | Barra lateral de paquetes: «Cancelar» (Fase 3). |
| `package.create` | gui | Barra lateral de paquetes: «Paquete nuevo» (Fase 3). |
| `package.delete` | gui | Barra lateral de paquetes: «Eliminar». |
| `package.list` | gui | Barra lateral de paquetes y filtro por paquete (Fase 3). |
| `package.pause` | gui | Barra lateral de paquetes: «Pausar». |
| `package.rename` | gui | Barra lateral de paquetes: «Renombrar» (Fase 3). |
| `package.resume` | gui | Barra lateral de paquetes: «Reanudar». |
| `queue.create` | exception | Administración de colas por CLI/API; la GUI lista las colas y filtra por ellas, no las administra. |
| `queue.list` | gui | Barra lateral de colas. |
| `queue.remove` | exception | Administración de colas por CLI/API; la GUI lista las colas y filtra por ellas, no las administra. |
| `queue.schedule` | exception | Administración de colas por CLI/API; la programación de una descarga sí está en el diálogo de alta. |
| `remote.device.revoke` | gui | Diálogo de control remoto: revocar cada dispositivo (Fase 3). |
| `remote.devices` | gui | Diálogo de control remoto: lista de dispositivos emparejados (Fase 3). |
| `remote.enable` | gui | Diálogo de control remoto: «Emparejar» (URL y token de sesión). |
| `remote.pair.code` | gui | Diálogo de control remoto: «Generar código» por dispositivo (Fase 3). |
| `remote.revoke` | gui | Diálogo de control remoto: «Revocar» la sesión clásica. |
| `remote.status` | gui | Diálogo de control remoto: estado al abrir. |
| `rss.check_now` | gui | Panel RSS: «Comprobar ahora». |
| `rss.feed.add` | gui | Panel RSS: formulario de suscripción. |
| `rss.feed.list` | gui | Panel RSS: lista con último sondeo y último error por feed (Fase 3). |
| `rss.feed.remove` | gui | Panel RSS: «Quitar». |
| `rss.feed.update` | gui | Panel RSS: «Editar», el formulario del alta precargado. |
| `stats.summary` | gui | Panel de estadísticas: totales, por tipo, por categoría y últimos 30 días (Fase 5). |
| `settings.get` | gui | Preferencias: lectura de todos los ajustes. |
| `settings.update` | gui | Preferencias: guardado de todos los ajustes. |
| `site_login.list` | gui | Preferencias → Contraseñas de sitios. |
| `site_login.remove` | gui | Preferencias → Contraseñas de sitios: quitar un origen. |
| `site_login.set` | gui | Preferencias → Contraseñas de sitios: guardar un origen. |
| `site_rule.list` | gui | Reglas de sitios del grabber y de preferencias. |
| `site_rule.remove` | gui | Reglas de sitios: quitar una regla. |
| `site_rule.upsert` | gui | Reglas de sitios: crear o editar una regla. |
| `system.hello` | gui | Arranque: negociación de protocolo con el daemon. |
| `system.open` | exception | Puente hacia la GUI: es el daemon quien pide abrir Segmenta para una tarea; no es un control que la GUI ofrezca. |
| `system.shutdown` | exception | Ciclo de vida del servicio (systemd/CLI): la aplicación no apaga el daemon que la sirve. |
| `system.status` | gui | Estado del daemon que la ventana consulta al conectar. |
| `torrent.add` | gui | Diálogo de alta, tipo Torrent (un magnet o un `.torrent` siempre es torrent) (Fase 3). |
| `torrent.probe` | exception | El sondeo ocurre dentro de `torrent.add` al dar de alta; el sondeo suelto es una comprobación previa de CLI/API. |
| `torrent.status` | exception | El estado de un torrent es el de su descarga: la GUI usa la vista unificada `download.list`/`download.status`. |
| `update.apply` | exception | Auto-actualización (0.8.1): el botón «Actualizar ahora» del cartel llega en el PR de GUI de la misma fase y lo reclasifica; la CLI no lo ofrece porque instalar es un gesto de la aplicación. |
| `update.check_now` | exception | Auto-actualización (0.8.1): la CLI lo ofrece con `segmenta update check`; el cartel y la página «Actualizaciones» de Preferencias llegan en el PR de GUI de la misma fase y lo reclasifican. |
| `update.postpone` | exception | Auto-actualización (0.8.1): la CLI lo ofrece con `segmenta update postpone`; el botón «Ahora no» del cartel llega en el PR de GUI de la misma fase y lo reclasifica. |
| `update.skip` | exception | Auto-actualización (0.8.1): la CLI lo ofrece con `segmenta update skip`; el botón «Saltar esta versión» de Preferencias llega en el PR de GUI de la misma fase y lo reclasifica. |
| `update.status` | exception | Auto-actualización (0.8.1): la CLI lo muestra con `segmenta update status`; la página «Actualizaciones» de Preferencias llega en el PR de GUI de la misma fase y lo reclasifica. |
| `vpn.status` | gui | Píldora VPN de la cabecera. |
