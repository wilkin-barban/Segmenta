# Segmenta 0.8.0

Captura, hosters y control remoto, más el programa de mejora integral. Los enlaces que
antes había que bajar a mano ahora se resuelven solos, el control remoto viaja cifrado y
cada teléfono emparejado se puede revocar por separado; y sobre esa base, la ventana gana
el vídeo con sesión, las categorías, los torrents a la carta, el RSS editable y las
estadísticas locales. La base de datos y los ajustes de v0.7.0 se conservan; las
migraciones son aditivas.

## Extractores nativos

Un enlace deja de ser una página web que se guarda con nombre de archivo:

| Servicio | Qué resuelve |
| --- | --- |
| **Google Drive** | archivos (incluido el intersticial de archivos grandes) y exportación de Docs/Sheets/Slides a Office |
| **MediaFire** | el enlace real del botón de descarga |
| **Rapidgator** | el enlace anunciado en la página, con aviso cuando caducó |
| **Internet Archive** | el archivo del ítem, elegido por su metadata |
| **Gofile** | el archivo más grande del share |
| **GitHub releases** | el asset publicado, con su **SHA-256** cuando GitHub lo publica |
| **Hugging Face** | modelos y datasets, con el **SHA-256** del objeto LFS |

Cuando el servicio cambia y el extractor ya no reconoce la página, la descarga **falla con un
motivo** en vez de guardar el HTML. Eso es deliberado: un `.html` con nombre de archivo se
descubre recién al abrirlo.

## FTP y FTPS segmentado

`ftp://` y `ftps://` se descargan con el mismo motor de segmentos que HTTP: sondeo `SIZE` y
`MDTM`, `REST` + `RETR` pasivo, `DiskWriter` por offsets y el tope por host de siempre.

- **TLS explícito e implícito**, con `PBSZ`/`PROT P` para que el canal de datos también vaya
  cifrado.
- La IP que el servidor anuncia en `PASV` **se ignora**: se conecta al host del control, que es
  lo que evita el rebote de FTP y los problemas detrás de NAT.
- La reanudación se valida con `MDTM` **antes** de emitir `REST`: si el archivo remoto cambió,
  se niega en vez de empalmar dos versiones.

## Captura masiva

- **Patrones**: `foto_[01-25].jpg` se expande con su relleno, hasta 1000 URLs; un rango mayor se
  rechaza diciendo cuántos pedía.
- **Rastreo de carpetas**: listados `Index of`, sin salir del host ni del subárbol, con cotas de
  profundidad, carpetas y archivos. Cuando una cota corta la lista, **se dice cuál**.
- **ZIP remoto**: el árbol interno se lista por `Range` leyendo sólo el final del archivo
  (ZIP64 incluido), sin bajar el `.zip` completo, y una entrada suelta se descarga y se verifica
  contra su CRC-32.
- **Link Grabber**: se pega una lista, el daemon dice qué va a encolar y qué rechaza —con el
  motivo de cada línea— y la ventana lo muestra antes de encolar.

## Control remoto

- **HTTPS con certificado local** y huella SHA-256. La clave se guarda con permisos `0600` y se
  repara si estaba suelta; el certificado cubre loopback y las IPs de la LAN.
- **Página móvil embebida** con estado, alta de enlaces, filtros y acciones por fila, en tema
  claro/oscuro y en es/en/pt.
- **Un token por dispositivo** y **códigos de emparejamiento** de ocho dígitos, un solo uso, diez
  minutos y cinco intentos. Revocar un teléfono no desconecta a los demás.

## Vídeo con sesión y en tu idioma

Las descargas de vídeo pueden usar las **cookies de tu navegador** (o de un archivo) para los
sitios que piden sesión o ponen control anti-bot, con página propia en Preferencias. Los
subtítulos se descargan o se incrustan en el mp4, el idioma de audio preferido manda en el
selector de formato, y los errores de yt-dlp se explican en lenguaje claro —anti-bot,
geo-bloqueo, vídeo privado— en vez de volcar la salida cruda.

## Categorías con carpeta propia

Cada tipo de descarga puede tener su categoría con su carpeta: lo que entra como vídeo,
audio, archivo o torrent cae donde le toca sin moverlo a mano después.

## Enlaces que caducan

Cuando el enlace de una descarga caduca, la tarea puede **refrescar la URL** y seguir donde
iba, en lugar de empezar de cero con una alta nueva.

## Torrents a la carta

Al añadir un torrent se eligen los archivos que interesan, con **aviso si dos archivos
chocan en el mismo nombre**, y la descarga secuencial tiene su interruptor. Los feeds RSS
ya pueden mover torrents, no solo descargas HTTP/HTTPS.

## RSS que se edita

El panel de suscripciones ya edita los feeds —nombre, URL, filtro y destino— sin perder el
historial de lo ya visto. Es la limitación que v0.7.0 declaraba y esta release la cierra.

## Estadísticas locales

La ventana muestra las estadísticas de uso de la propia máquina —sin cuentas ni envío de
datos—: cuánto se ha descargado, por dónde y con qué resultado.

## Archivos protegidos y papelera

Al extraer archivos con contraseña, las últimas contraseñas usadas se ofrecen de nuevo
(MRU) en vez de teclearlas cada vez. Y lo que la aplicación elimina va a la **Papelera**
del escritorio (XDG), recuperable, no a un borrado definitivo.

## Extensión más honesta

La extensión pide solo los permisos que de verdad usa —salen `scripting` y `activeTab`—,
su popup muestra el error real cuando el daemon no responde en vez de una lista vacía, y
la detección del Firefox empaquetado de Ubuntu (Snap) ya no ofrece un host incompatible.

## Fiabilidad

- El emparejamiento remoto ya no puede dejar su certificado a medias si dos arranques
  coinciden generándolo.
- Una notificación del daemon que llega a mitad de una respuesta ya no corrompe esa
  respuesta en la GUI, la CLI o el host de la extensión (empalme de marcos IPC).

## Instalación

```bash
sudo apt install ./segmenta_0.8.0-1_amd64.deb
systemctl --user daemon-reload
systemctl --user enable --now segmenta.socket
segmenta hello
```

## Notas

- DoT sigue sin estar incluido en este build y devuelve un error que lo dice; PAC no aplica
  porque evaluarlo requiere un intérprete de JavaScript que el proyecto no incorpora.
- La suplantación TLS (perfil `chrome`) continúa como *seam* sin C++: se rechaza con un error
  que nombra la feature faltante.

## Limitaciones conocidas

- La sección de paquetes lista y acciona, pero no filtra la lista de descargas por paquete.
- Reproducir mientras descarga, blocklists y trackers de torrent y la geolocalización
  quedan fuera de esta release, en decisión aparte.
