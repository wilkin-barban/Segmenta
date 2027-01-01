# Segmenta 0.8.2

## Novedades

- **La primera actualización que llega sola.** Si tienes la 0.8.1, esta
  versión se ofrece dentro de la propia aplicación: el cartel te enseña
  estas notas y el botón «Actualizar ahora» la descarga, la comprueba y
  la instala, sin que tengas que bajar ningún paquete a mano. Al final,
  el historial de la página **Actualizaciones** de Preferencias guarda
  cómo fue todo el ciclo.

## Arreglos

- Nada más que declarar en esta versión: arreglos internos y mejoras de
  estabilidad.

## Instalación

Si vienes de una versión anterior a la 0.8.1, esta también se puede
instalar a mano, como siempre:

```bash
sudo apt install ./segmenta_0.8.2-1_amd64.deb
systemctl --user daemon-reload
systemctl --user enable --now segmenta.socket
segmenta hello
```

## Notas

- Actualizar no toca tus descargas: las que estén en curso se reanudan
  solas tras el reinicio del servicio.
- Queda guardado el paquete de la versión anterior, por si hiciera falta
  volver atrás a mano.
