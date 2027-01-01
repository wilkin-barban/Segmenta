# Segmenta 0.8.1

## Novedades

- **Segmenta se actualiza solo.** Cuando haya una versión nueva, un cartel
  en la ventana te avisa, te enseña qué trae y la instala con un toque,
  sin descargar paquetes a mano ni abrir una terminal. La descarga llega
  en segundo plano y el paquete se comprueba antes de instalarse: si no
  coincide con lo publicado, no se instala.
- **Tú decides cuándo.** El cartel ofrece «Actualizar ahora» y «Ahora no»
  (te lo recuerda en una semana). En Preferencias, la página nueva
  **Actualizaciones** muestra la versión que tienes, la última publicada,
  el historial de actualizaciones y el botón «Saltar esta versión» para
  no volver a ver una que no quieras.
- **La extensión se prepara sola.** Su carpeta pasa a estar siempre en el
  mismo sitio, así que tras una actualización solo hay que recargarla en
  el navegador: la aplicación te avisa con un mensaje que abre la carpeta.

## Arreglos

- Nada más que declarar en esta versión: el resto son las piezas internas
  de la propia actualización automática.

## Instalación

Esta es la última que se instala a mano; las siguientes llegarán solas.

```bash
sudo apt install ./segmenta_0.8.1-1_amd64.deb
systemctl --user daemon-reload
systemctl --user enable --now segmenta.socket
segmenta hello
```

## Notas

- Actualizar no toca tus descargas: las que estén en curso se reanudan
  solas tras el reinicio del servicio.
- Queda guardado el paquete de la versión anterior, por si hiciera falta
  volver atrás a mano.
