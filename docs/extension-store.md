# Extensión de Segmenta — permisos, paquetes y publicación en tiendas

Estado tras la Fase 2 del programa de mejora integral: permisos auditados al mínimo que el
código ejerce, paquetes reproducibles para Chromium y Firefox, y esta ficha con todo lo que
las tiendas piden. La publicación efectiva queda como paso de Wilkin: exige sus cuentas de
desarrollador (ver «Pasos para publicar»).

## 1) Auditoría de permisos (Fase 2)

Cada permiso del manifiesto se contrastó con el código que lo ejerce (`extension/shared/`,
`extension/chromium/`, `extension/firefox/`). Resultado:

| Permiso | Antes | Después | Motivo |
|---|---|---|---|
| `nativeMessaging` | sí | **sí** | Es el puente con `segmenta-host`: sin él la extensión no puede hablar con el daemon. Lo usa `shared/browser-api.js` (`sendNativeMessage`). |
| `storage` | sí | **sí** | Caché de ajustes del daemon y capturas pendientes entre reinicios del worker (`background.js`). |
| `downloads` | sí | **sí** | Captura de descargas del navegador: `onCreated`, `pause`/`resume`/`cancel`/`erase` y `search` para el watchdog. |
| `contextMenus` | sí | **sí** | «Añadir a Segmenta» sobre enlaces (magnet/torrent) desde el menú contextual. |
| `notifications` | sí | **sí** | Avisos de captura y de tarea añadida (`notifications.create` en `background.js`). |
| `alarms` | sí | **sí** | El watchdog de capturas: es el único temporizador que sobrevive a la suspensión del worker MV3. |
| `scripting` | sí | **fuera** | Declarado pero sin un solo uso: no hay `executeScript` ni inyección dinámica en todo el código; los content scripts son estáticos en el manifiesto. |
| `activeTab` | sí | **fuera** | Declarado pero sin un solo uso: ningún código lee la pestaña activa (`tabs` no se usa); el popup es declarado y el panel vive en content scripts estáticos. |
| `host_permissions` (youtube.com, youtu.be) | sí | **sí** | Los content scripts del panel de YouTube solo corren en esos dos orígenes. |
| `optional_host_permissions` (`https://*/*`) | sí | **sí** | Opcional y bajo demanda: solo se pide cuando una captura lo necesita; no se concede al instalar. |

La suite de la extensión fija la lista exacta en `tests/manifest.test.mjs` y
`tests/pack.test.mjs`: si un permiso vuelve sin uso, la suite lo caza.

## 2) Paquetes

Generados con la herramienta del repo (determinista, sin dependencias):

```sh
node extension/tools/pack.mjs            # escribe en dist/
node extension/tools/pack.mjs --check    # solo valida locales y contenido
```

| Paquete | Destino | Contenido |
|---|---|---|
| `dist/segmenta-extension-<versión>.zip` | Chrome Web Store y carga manual en la familia Chromium | Manifiesto MV3 con `key` (id estable `kdeldnifdbpemnhfpmhonlnibbhnoaan`), `_locales` es/en/pt_BR, iconos 16/32/48/128 |
| `dist/segmenta-firefox-<versión>.zip` | Firefox Add-ons (AMO) y carga temporal | Manifiesto MV3 con id gecko `segmenta@wilkin.github.io`, mismos locales e iconos |

Notas de tienda sobre los paquetes:

- **Chrome Web Store** no firma el zip: la tienda lo firma al publicar. El `key` del
  manifiesto fija el id en desarrollo; la tienda asigna el suyo al publicar la primera
  versión (si difiere, hay que actualizar `CHROMIUM-ID.txt`, `install-native.sh` y los
  manifiestos de host empaquetados en `packaging/native-messaging/` con el id definitivo,
  porque `allowed_origins` del host depende de él).
- **AMO** firma el paquete al subirlo (listado o «self-distribution»); el zip tal cual es
  el artefacto a subir. Para carga temporal en `about:debugging` no hace falta firma.
- Los iconos de tienda (16/32/48/128) ya viajan en el paquete; la imagen promocional de
  1280×800 y las capturas del listado pueden salir de `docs/qa/screenshots/`
  (`extension-youtube.png`, `firefox-youtube-panel.png`, `capture-confirmation.png`).

## 3) Ficha de listado (lista para pegar)

- **Nombre:** Segmenta
- **Descripción corta (del propio manifiesto, es):** «Descarga videos, audio y playlists de
  YouTube y flujos HLS/DASH públicos con Segmenta.» (en/pt_BR en `_locales`).
- **Categoría sugerida:** Productividad / Descargas.
- **Justificaciones de permisos** (Chrome Web Store las pide una a una; AMO las lee el
  revisor):
  - `nativeMessaging`: «La extensión es el compañero del escritorio de Segmenta: envía las
    URL al host nativo `io.github.wilkin.segmenta`, que las pasa al daemon local. Sin este
    permiso la extensión no tiene función.»
  - `downloads`: «Detecta las descargas que inicia el navegador para ofrecer pasarlas a
    Segmenta, y las pausa/reanuda/cancela solo cuando el usuario lo confirma.»
  - `contextMenus`: «Añade la opción "Añadir a Segmenta" al menú contextual de enlaces.»
  - `notifications`: «Avisa cuando una captura se completa o necesita confirmación.»
  - `alarms`: «Un temporizador de vigilancia recupera capturas si el service worker se
    suspende; es el único mecanismo que sobrevive a la suspensión en MV3.»
  - `storage`: «Guarda ajustes y capturas pendientes entre reinicios del worker.»
  - Host permissions de YouTube: «El panel de calidades se inyecta solo en youtube.com y
    youtu.be.» El acceso amplio (`https://*/*`) es **opcional** y solo se solicita en el
    momento de una captura que lo necesita.
- **Privacidad:** la extensión no recoge ni envía datos a terceros: todo el tráfico va al
  host nativo local. No hay analítica ni código remoto (la suite prohíbe `innerHTML`,
  `eval` y URLs remotas en el código). La declaración de la tienda debe decir exactamente
  eso; Segmenta no necesita política de privacidad externa si la tienda acepta la
  declaración de «sin recopilación» — si la exige como URL, ese texto es decisión de Wilkin.

## 4) Pasos para publicar (solo Wilkin puede hacerlos)

**Chrome Web Store**
1. Cuenta de desarrollador de Chrome Web Store (registro único, con su coste) a nombre de Wilkin.
2. Subir `dist/segmenta-extension-<versión>.zip`, completar la ficha de arriba y las
   declaraciones de privacidad y de permisos.
3. Anotar el id definitivo que asigne la tienda y actualizar id + `allowed_origins` (ver §2)
   antes de distribuir el host con ese id.

**Firefox Add-ons (AMO)**
1. Cuenta de desarrollador en addons.mozilla.org.
2. Subir `dist/segmenta-firefox-<versión>.zip` para firma (listado público o distribución
   por cuenta propia) con las notas de revisor de §3.
3. El XPI firmado resultante es el que se distribuye fuera de AMO si se elige esa vía.

**Snap y Flatpak (verificado en la Fase 2, sin acción de tienda)**
- En Ubuntu, Firefox y Chromium se instalan como **Snap**: el navegador vive en una caja y
  **no puede lanzar el host nativo** del sistema. Segmenta lo detecta —incluido el shim de
  `/usr/bin` que Ubuntu pone delante del snap— y lo dice en la página Navegadores y en
  `install-native.sh` en vez de instalar un manifiesto que el navegador nunca leería.
- Con navegadores **Flatpak** pasa lo mismo: la detección los marca como no compatibles
  con el host. La vía práctica hoy es un navegador instalado como paquete clásico (.deb).
