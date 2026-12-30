# Mis arreglos

Esta rama es PixelPerch con estos arreglos y funciones encima:

- El Inicio sale centrado con la barra ([#458](https://github.com/Rover1218/PixelPerch/pull/458), de casual1st).
- La barra escondida sale al abrir el Inicio ([#514](https://github.com/Rover1218/PixelPerch/pull/514)).
- El botón de Claude y los demás de la pestaña IA van a la pestaña ya abierta ([#516](https://github.com/Rover1218/PixelPerch/pull/516), de kuman002).
- La rueda cambia volumen y brillo ([#449](https://github.com/Rover1218/PixelPerch/pull/449), de enigmacpp).
- La pestaña IA muestra cuánto se usó del plan de Claude.
- Los archivos se envían al celular con Quick Share, sin instalar nada en él (de [Notch](https://github.com/Leozz18/notch), de Leozz18).
- La captura también marca y copia el texto que se ve en la pantalla, con el lector que trae Windows (parte de
  [#324](https://github.com/Rover1218/PixelPerch/pull/324), de th3Sisyphus).

Para actualizar, abrí `actualizar.cmd`. Hace falta Git, Rust y las herramientas
de C++ de Visual Studio. Con `-Probar` hace todo menos instalar.

Si un arreglo ya viene en la versión oficial, lo saltea. Si choca o falla una
prueba, no instala nada.
