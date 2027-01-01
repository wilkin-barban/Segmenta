# Segmenta — Actualización automática desde la app (0.8.1)

Fase posterior al plan de 6 fases (cerrado con la 0.8.0, PR #17). La ordenó Wilkin el
01/01/2027 («tienes luz verde, el cuestionario vamos con lo recomendado») como orden de
fase: la cadena completa corre bajo esa orden —4 PR, release 0.8.1, siembra en su
máquina y ensayo real con una 0.8.2 auto-instalada—, reportando cada puerta. El diseño
aprobado íntegro vive en el estudio de esta fase; aquí queda el registro de ejecución.

## Decisiones cerradas (las del cuestionario, todas con lo recomendado)

1. Privilegio: `pkexec` + regla polkit sin contraseña para una acción propia; el
   ayudante root es efímero, no acepta argumentos y re-verifica el SHA-256 del .deb
   contra la API de GitHub antes de `dpkg -i`.
2. El chequeo vive en el daemon (la GUI no tiene cliente HTTP).
3. Cadencia: al arrancar con freno de 6 h sobre el último chequeo persistido y cada
   24 h en marcha; solo releases estables (`releases/latest`).
4. «Ahora no» silencia la versión 7 días; «Saltar esta versión» la silencia para
   siempre; ambas cosas viven en los ajustes del daemon.
5. El «qué hay de nuevo» es el cuerpo de la GitHub Release (ver
   `packaging/release-notes-guide.md`).
6. Verificación del .deb: SHA-256 contra el `digest` que la API de GitHub publica
   para el asset (comprobado a mano contra la 0.8.0 antes de diseñar).
7. Al detectar una versión nueva, el daemon la descarga en segundo plano; el cartel
   ofrece «lista para instalar», nunca «descargando…».
8. Ensayo real: una 0.8.2 menor se publica y la máquina de Wilkin se auto-actualiza
   con el mecanismo nuevo, sin tocarla a mano.
9. La carpeta de la extensión pasa a una ruta fija sin versión
   (`~/.local/share/segmenta/extensions/<familia>/`), preparada por el daemon.
10. Actualizar con descargas activas está permitido: el reinicio del servicio las
    interrumpe y se reanudan solas, como en cualquier reinicio.

Además: kit de rollback con el .deb de la versión instalada guardado antes de
actualizar, página «Actualizaciones» en Preferencias con el registro de lo que el
actualizador hizo, y toast final tras actualizar cuyo único paso manual es recargar
la extensión en el navegador.

## Los 4 PR

1. **Chequeo en el daemon**: módulo `update` (parseo de versiones y de la respuesta
   de GitHub), estado persistido en ajustes (`update_*`), métodos IPC
   `update.status` / `update.check_now` / `update.postpone` / `update.skip`,
   notificación `update.event`, bucle de 60 s en el arranque del daemon que llama a
   `update_check_due`, subcomando `segmenta update` en la CLI y test de integración
   contra un feed falso local (`SEGMENTA_UPDATE_FEED_URL`, solo builds de depuración).
2. **Descarga y verificación**: al detectar, descarga del .deb en segundo plano con
   progreso en el estado, verificación SHA-256 contra el digest de la API, kit de
   rollback, `update.apply` preparado (fase `ready`) y refresco de la carpeta de
   extensión a la ruta fija al quedar lista la actualización.
3. **Privilegio y empaquetado**: el .deb instala `/usr/libexec/segmenta-update-helper`
   (root, sin argumentos, re-verifica y hace `dpkg -i`) y la regla polkit
   `org.segmenta.update.policy`; `update.apply` lo invoca vía `pkexec` y sigue el
   resultado tras el reinicio del servicio; `check-package.sh` exige ambos ficheros.
4. **GUI**: banner con las novedades y «Actualizar ahora» / «Ahora no», página
   «Actualizaciones» en Preferencias (versión actual, última comprobación, botón de
   comprobar, interruptor de chequeo automático, «Saltar esta versión» y el registro),
   toast tras actualizar con el recordatorio de recargar la extensión, y la guía de
   notas de release en `packaging/release-notes-guide.md`.

## Release y ensayo

- **0.8.1** por la vía de la Fase 6 (PR de versión, tag, GitHub Release con los 3
  assets); sus notas presentan la auto-actualización y cumplen ya la guía de notas.
- **Siembra**: instalación manual de la 0.8.1 en la Ubuntu de Wilkin por la vía de la
  0.8.0, verificando versión, datos intactos por conteos, regla polkit y ayudante en
  su sitio, y la carpeta de extensión migrada a la ruta fija. La extensión debe
  cargarse desde la ruta nueva una última vez (gesto de Wilkin en Chrome).
- **0.8.2 de ensayo**: cambio menor y visible; la máquina la detecta y se
  auto-actualiza sola. Si el mecanismo falla, no se repara en caliente: la máquina
  queda en 0.8.1 funcionando y el fallo se reporta con su evidencia.

## Registro de ejecución

- PR 1 (chequeo en el daemon): PR #18, rama `feat/update-check`. Suite local del
  daemon, la CLI y i18n en verde (incluye el test de integración nuevo contra un
  feed falso y el inventario IPC con los cuatro métodos clasificados `exception` a
  la espera del PR de GUI, que los reclasifica). Dos notas de la pasada local: el
  test de integración cazó su propia carrera al afirmar el historial (el registro
  `found` llega un instante después de persistir la versión; el test ahora lo
  espera), y la ayuda de la CLI exige las cadenas localizadas de cada subcomando
  nuevo en `HELP_TEXT`. CI del PR en verde (gates, package, clean-install) y
  mergeado: main `328da33`.
- PR 2 (descarga y verificación): rama `feat/update-download`. Al detectar, el
  daemon descarga el .deb en segundo plano con progreso en el estado, verifica
  tamaño y SHA-256 contra el digest de la API (sin digest publicado no se prepara
  nada: fallo cerrado), lo deja en `$XDG_STATE_HOME/segmenta/updates/` y prepara el
  kit de rollback con el .deb de la versión en curso, traído de su propia release.
  `update.apply` valida que haya un paquete verificado y pasa la fase a
  `installing` (la invocación privilegiada llega en el PR 3). La carpeta de la
  extensión pasa a la ruta fija sin versión y la reconciliación de arranque del
  daemon la prepara para la versión en curso (y reanuda una descarga interrumpida
  por un reinicio). Tests locales: integración nueva de descarga/verificación/
  rollback, inventario IPC y la lib del daemon (63) en verde; clippy limpio. CI
  del PR en verde y mergeado: main `dab0d5c`.
- PR 3 (privilegio y empaquetado): rama `feat/update-privilege`. La acción polkit
  `org.segmenta.update` (en `packaging/org.segmenta.update.policy`, instalada en
  `/usr/share/polkit-1/actions/`) autoriza sin contraseña, solo a la sesión local
  activa, un único programa con un único argumento: `/usr/bin/segmenta-daemon
  update-helper`. El ayudante es un modo del propio binario del daemon (no un
  script aparte: misma superficie de privilegio, sin intérpretes): no acepta más
  argumentos, lee solo la versión pendiente del marcador del usuario, re-deriva
  el SHA-256 de esa release desde la API de GitHub como root, exige que el
  paquete preparado coincida y solo entonces ejecuta `dpkg -i`; deja el
  resultado en `install-result.json` y pide el reinicio del servicio desde una
  unidad transitoria (fuera del cgroup del servicio, para que el reinicio no se
  mate a sí mismo). `update.apply` escribe el marcador, borra resultados
  anteriores y sigue el desenlace; la reconciliación de arranque cierra el
  ciclo cuando la versión preparada resulta ser la que ya corre. Sin script
  postinst: los valores por defecto de la propia acción polkit bastan (no se usa
  rules.d). `check-package.sh` exige la política dentro del .deb. Tests locales:
  integración del flujo apply→ayudante con un sustituto que cumple el contrato
  del fichero de resultado, lib del daemon (64) e inventario en verde; clippy
  limpio. El ayudante real (root, dpkg de verdad) se ejercita en la siembra y el
  ensayo sobre la máquina de Wilkin, como manda la decisión 8.
- PR 4 (GUI): rama `feat/update-gui`. Cartel `adw::Banner` sobre el contenido
  (versión ofrecida, progreso de descarga o «instalando») cuyo botón abre el
  diálogo de novedades: el cuerpo de la release convertido a Pango con un
  subconjunto conservador (títulos, listas, negritas, cursivas, código y
  enlaces; las tablas se degradan a líneas y el HTML se escapa), enlace «ver
  en GitHub» de repliegue y botones «Actualizar ahora» (`update.apply`) y
  «Ahora no» (`update.postpone`). Página «Actualizaciones» en Preferencias:
  estado, «Buscar ahora», interruptor de chequeo automático (ajuste
  `update_auto_check`), «Saltar esta versión» e historial localizado. Toast
  tras una instalación confirmada que ofrece abrir la carpeta de la extensión
  para recargarla, y relanzamiento de la GUI cuando `system.hello` anuncia una
  versión del daemon distinta de la conocida. El inventario IPC reclasifica
  los cinco métodos `update.*` a `gui`. Queda documentado en
  `packaging/release-notes-guide.md` que el cuerpo de la GitHub Release ES el
  texto «qué hay de nuevo» que la app muestra, con su fuente
  (`packaging/release-notes-<versión>.md`) y su formato.
- Release 0.8.1: PR de versión `release/0.8.1` con el patrón de la 0.8.0
  (workspace y lockfile, manifiestos de la extensión y su test, nombres de los
  zip del paquete, metainfo en packaging y en data de la GUI, README,
  CHANGELOG y `packaging/release-notes-0.8.1.md`, que ya cumple la guía de
  notas: presenta la auto-actualización en lenguaje llano). Tras el merge:
  tag `v0.8.1`, GitHub Release con los tres assets verificados de vuelta,
  siembra manual en la Ubuntu de Wilkin y ensayo real con la 0.8.2
  auto-instalada por el mecanismo nuevo (decisión 8).
