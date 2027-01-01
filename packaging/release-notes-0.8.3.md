# Segmenta 0.8.3

## Arreglos

- **El actualizador ya se reinicia solo.** En la versión anterior la
  actualización se instalaba, pero el servicio no volvía a arrancar por
  sí mismo: había que reiniciarlo a mano para estrenar la versión nueva
  y el historial se quedaba a mitad de camino. Ahora el ciclo se cierra
  completo — se instala, el servicio se reinicia solo y el historial de
  la página **Actualizaciones** de Preferencias lo deja registrado —.

## Instalación

Si vienes de una versión anterior a la 0.8.1, esta también se puede
instalar a mano, como siempre:

```bash
sudo apt install ./segmenta_0.8.3-1_amd64.deb
systemctl --user daemon-reload
systemctl --user enable --now segmenta.socket
segmenta hello
```

## Notas

- Actualizar no toca tus descargas: las que estén en curso se reanudan
  solas tras el reinicio del servicio.
- Queda guardado el paquete de la versión anterior, por si hiciera falta
  volver atrás a mano.
- Si actualizas desde la 0.8.2, el reinicio final lo sigue pidiendo la
  versión anterior, que aún trae el fallo: cuando esta se instale,
  reinicia el servicio una vez a mano
  (`systemctl --user restart segmenta.service`). De la 0.8.3 en adelante
  ya no hará falta.
