# Cómo se escriben las notas de una release

Desde la 0.8.1, Segmenta se actualiza solo, y **el cuerpo de la GitHub
Release es el texto «qué hay de nuevo» que la aplicación muestra** en el
cartel de actualización (el diálogo de novedades). No es un registro interno:
lo lee la persona que usa Segmenta para decidir si actualiza. Escríbelo para
ella.

## La regla

- La fuente del texto es `packaging/release-notes-<versión>.md` de este
  repositorio. El cuerpo de la GitHub Release sale de ese fichero y ambos
  deben coincidir: si corriges uno, corrige el otro.
- Mejoras visibles primero, en lenguaje llano: qué puede hacer ahora la
  persona, o qué le funciona mejor. Nada de jerga interna, números de PR,
  hashes de commit ni nombres de módulos como contenido principal.
- Si una release no trae nada visible (solo arreglos internos), dilo en una
  línea llana («Arreglos internos y mejoras de estabilidad») en vez de dejar
  el cuerpo vacío.

## Formato que la aplicación renderiza bien

El diálogo convierte un subconjunto de Markdown: encabezados (`#`, `##`,
`###`), listas con `-`, **negritas**, *cursivas*, `código` y enlaces
`[texto](url)`. Todo lo demás se enseña como texto literal.

- Párrafos cortos y listas; un título `## Novedades` y, si hace falta,
  `## Arreglos`.
- Sin tablas (se degradan a líneas con «·») y sin HTML (se enseña escapado).
- Longitud razonable: lo que cabe en una ventana sin hacer scroll eterno;
  el detalle largo va en el CHANGELOG, no aquí. El enlace «ver en GitHub»
  del diálogo es el repliegue para quien quiera más.

## Ejemplo mínimo

```markdown
## Novedades

- Segmenta se actualiza solo: cuando haya una versión nueva, un cartel te
  avisa y la instala con un toque.
- La extensión del navegador se prepara sola en su carpeta de siempre.

## Arreglos

- Las descargas reintentadas ya no pierden su posición en la lista.
```
