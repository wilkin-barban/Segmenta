# Segmenta Fase 2 — extensión del navegador: permisos mínimos, estados honestos y paquetes de tienda

Tercera fase del programa de mejora integral (tras la Fase 0, PR #1, y la Fase 1, PR #2).
Cierra lo que el estudio marcó para la extensión: permisos declarados que el código no
ejercía, un popup que enseñaba una lista vacía falsa cuando el daemon no respondía, y la
detección de navegadores empaquetados que no alcanzaba al shim Snap de Ubuntu.

## Qué se hizo

- **Auditoría de permisos.** Cada permiso del manifiesto MV3 (Chromium y Firefox) se
  contrastó con el código que lo ejerce. Salen `scripting` y `activeTab`: declarados sin un
  solo uso en todo el código (no hay `executeScript` ni lectura de la pestaña activa; los
  content scripts son estáticos). Se quedan, con motivo documentado en
  `docs/extension-store.md`: `nativeMessaging`, `storage`, `downloads`, `contextMenus`,
  `notifications`, `alarms`, los host permissions de YouTube y el opcional
  `https://*/*` bajo demanda. La suite fija la lista exacta (`manifest.test.mjs`,
  `pack.test.mjs`): un permiso que vuelva sin uso rompe la suite.
- **El popup ya no miente.** La lista de descargas leía `reply.tasks`, pero el host entrega
  el resultado en `reply.data.tasks`: con el daemon sano la lista salía siempre vacía. Y
  cuando el host o el daemon fallaban, el popup enseñaba «sin descargas» en vez del error.
  Ahora: la lista lee `reply.data`; un fallo muestra la tarjeta de error existente con el
  mensaje explicado (`errorDaemonUnavailable` / `errorHostUnavailable`, es/en/pt_BR) y la
  lista vacía solo aparece cuando el daemon responde sin tareas. Cubierto por tests con la
  forma real de la respuesta del host (`downloads.test.mjs`).
- **Detección Snap por shim.** `which firefox` en Ubuntu resuelve a `/usr/bin/firefox`,
  un shim del sistema de paquetes que reenvía al Snap: la detección por ruta lo daba por
  clásico y ofrecía instalar un host que ese Firefox nunca puede lanzar. `browsers.rs`
  reconoce ahora el marcador del shim (paquete `firefox` de tipo `deb` cuyo mantenedor es
  «Mozilla» en la salida de `apt-cache policy`, verificado contra la máquina real) y lo
  marca no compatible, con el mismo motivo que el Snap directo. La página Navegadores de
  la GUI y `install-native.sh` cuentan lo mismo.
- **install-native.sh con el mismo criterio.** Si el binario del navegador es un shim Snap
  o un Flatpak, el script lo salta con el aviso correspondiente en vez de escribir un
  manifiesto inútil; si no escribe ninguno, sale con error y la explicación. Tests con
  navegadores falsos de los cuatro tipos (clásico, snap, shim, flatpak).
- **Empaquetado y ficha de tienda.** `docs/extension-store.md`: tabla de permisos
  antes/después con motivos, los dos paquetes que genera `extension/tools/pack.mjs`
  (Chromium y Firefox, verificados: 19 ficheros, locales es/en/pt_BR, iconos 16–128),
  justificaciones de permisos listas para pegar en las tiendas, y los pasos de publicación
  que solo puede hacer Wilkin con sus cuentas de desarrollador. La publicación no se hace
  en esta fase.

## Verificación

- Suite en la PC: `cargo fmt --check` ✔, clippy de workspace ✔, `cargo test --workspace`
  **764 pasadas / 0 fallos**, GUI bajo Xvfb **136/136**, extensión **186/186**,
  `sync-shared --check` ✔. Aislamiento intacto: la base real quedó byte a byte idéntica
  tras la suite (sha256 `f7f50012…`, el mismo valor de las Fases 0 y 1) con el daemon real
  vivo y sin tocar.
- En vivo, con Chrome real (159) y perfil desechable, daemon aislado (socket, datos y
  `SEGMENTA_SOCKET` propios; el real nunca fue el destino): la extensión carga con el id
  estable y el conjunto de permisos reducido, leído por CDP
  (`nativeMessaging,storage,downloads,contextMenus,notifications,alarms`); el popup
  muestra «No hay descargas todavía.» con el daemon vacío, la tarea real añadida por CLI
  («1Mb.dat — Completada») con el daemon en marcha, y «El servicio de Segmenta no está
  disponible. Comprueba que esté en ejecución.» con el daemon parado y con el socket
  apuntando a un camino muerto. `install-native.sh` escribió el manifiesto de Chrome en el
  HOME desechable y saltó Firefox avisando que es un Snap.
- Hallazgo colateral del primer intento: sin `SEGMENTA_SOCKET` en el entorno de Chrome,
  el host resuelve el socket por defecto y el popup habló con el daemon real (solo lectura
  de la lista; la base quedó idéntica). Queda como nota de método: toda prueba de la
  extensión debe fijar `SEGMENTA_SOCKET` también para el navegador.

## Sin verificar

- Firefox en vivo: en esta máquina solo existe el Snap, que no puede cargar extensiones
  temporales ni lanzar el host; la variante de Firefox comparte byte a byte el código de
  Chromium (lo vigila `sync-shared`) y su paquete pasa la suite, pero no se ejecutó en un
  Firefox clásico.
- El estado «host no instalado» en el navegador real: el manifiesto del sistema
  (`/etc/opt/chrome/…`, del paquete .deb) hace que Chrome siempre encuentre un host; ese
  camino queda cubierto por los tests del popup y del fondo, no en vivo.
- La publicación en tiendas: preparada y documentada, pendiente de las cuentas de Wilkin.
