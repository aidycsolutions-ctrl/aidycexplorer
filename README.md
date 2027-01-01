# AidyCExplorer

Explorador de archivos ligero y moderno para Linux, escrito en Rust con GTK 4. Nació en AidyCOS, pero
funciona en cualquier distribución y se distribuye por separado.

- Lugares habituales (inicio, escritorio, documentos, descargas) y discos montados.
- Copiar, cortar, pegar, renombrar, carpeta nueva (`Ctrl+Mayús+N`) y papelera.
- Pegar lo copiado o cortado en otra app o en otra ventana, y al revés.
- Copiar la ruta de un archivo o carpeta con clic derecho → Copiar ruta.
- Poner una imagen (png, jpg o webp) como fondo de pantalla: clic derecho → Poner como fondo de
  pantalla. Funciona en AidyCOS (lo guarda Jugoo), GNOME, KDE Plasma, Xfce, Cinnamon, MATE, LXQt y
  LXDE. En Hyprland, Sway o i3 sin AidyCOS usa awww/swww, hyprpaper, swaybg o feh; con los tres
  últimos dura hasta cerrar la sesión.
- Arrastrar archivos a otra carpeta, a la barra de lugares o a otras apps (navegador, AidyChat…).
- Barra de ruta con migas: clic en cualquier carpeta para volver a ella; `Ctrl+L` o el lápiz
  para escribir una ruta.
- Vista de lista (nombre, tamaño, tipo, fecha) o iconos grandes (`Ctrl+1` / `Ctrl+2`);
  clic en una cabecera para ordenar.
- Ordenar por nombre (A-Z o Z-A), modificación, creación, tamaño o tipo: clic derecho en el fondo
  de la carpeta → Ordenar por. El orden elegido vale para todas las carpetas y se recuerda.
- Pulsa una letra y solo se ve lo que empieza por ella; escribe varias seguidas para afinar
  («fac»). `Intro` abre la primera, `Retroceso` borra una letra y `Esc` vuelve a mostrar todo.
- Panel de detalles a la derecha con previsualización de imágenes, datos del archivo y
  botones Abrir / Abrir con… (`F9` lo muestra u oculta).
- Icono propio para cada carpeta: clic derecho → Propiedades → Cambiar icono. Sirve un icono
  del tema o una imagen; se guarda en `.directory`, el mismo formato que usa Dolphin.
- Recuerda la última carpeta, la vista, el orden, los ocultos y el panel de detalles
  (en `~/.config/aidycexplorer/settings.ini`).
- Espacio libre del disco en la barra de estado y tamaño total de lo seleccionado.
- Tamaño de carpetas: al seleccionar una carpeta se calcula en segundo plano (la ventana
  no se congela); «Ver cuánto pesan las carpetas» llena la columna Tamaño de todas para
  poder ordenarlas. Se cancela solo al cambiar de carpeta; `F5` lo vuelve a medir.
- En ventanas angostas (pantalla dividida) se esconden solos los elementos accesorios.
- Reproductor integrado de audio y video: doble clic en el archivo. Sigue con los demás
  de la carpeta; `Espacio` pausa, `←`/`→` salta 5 s, `N`/`P` siguiente/anterior,
  `F` pantalla completa. Cerrar el explorador no corta la música.
- Extraer comprimidos: doble clic o clic derecho → «Extraer aquí» / «Extraer en…». Admite
  zip, 7z, rar, tar (gz, bz2, xz, zst), gz, bz2 y xz. Si trae varios elementos crea una carpeta
  con su nombre; nunca reemplaza archivos y se puede cancelar. Pide la contraseña de los zip y
  7z protegidos (los rar con contraseña no se admiten).
- Discos en la barra lateral: memorias USB, particiones y lo que esté en `/mnt`, `/media` o
  `/etc/fstab`. Los que están sin montar salen atenuados: un clic los monta y los abre. El
  botón ⏏ los expulsa.
- Abrir en terminal, con clic derecho sobre una carpeta (usa `$TERMINAL` o la primera que
  encuentre instalada).
- Abrir con… lista todos los programas instalados, con buscador. «Usar siempre» lo deja como
  predeterminado para ese tipo, también en lugar del reproductor integrado.
- Barra lateral a tu gusto: clic derecho en una carpeta → Anclar en. Clic derecho en la propia
  barra para crear, renombrar o quitar secciones.
- En AidyCOS, `Super+E` abre el explorador y las carpetas del sistema también lo usan.

```bash
aidycexplorer
aidycexplorer ~/Descargas
```

## Instalar en otro equipo

La forma más rápida, en cualquier Linux (instala para tu usuario, sin sudo):

```bash
curl -fsSL https://raw.githubusercontent.com/aidycsolutions-ctrl/aidycexplorer/main/install.sh | bash
```

Añade opciones así: `… | bash -s -- --system --default`. En Debian/Ubuntu también puedes
descargar el `.deb` de la página de
[Releases](https://github.com/aidycsolutions-ctrl/aidycexplorer/releases).

Ese comando compila el programa, así que necesita [Rust](https://rustup.rs) 1.92 o superior.
Con un paquete ya compilado no hace falta.

### Construir los paquetes

Construye los paquetes desde esta carpeta (necesita Rust y `dpkg-deb`; `fakeroot` es opcional).
El resultado solo funciona en sistemas con una glibc igual o más nueva que la del equipo donde
se construye: hazlo en la distribución más antigua que quieras cubrir.

```bash
./build-dist.sh
```

Deja en `dist/`:

- `aidycexplorer_<versión>_amd64.deb` para Debian, Ubuntu, Linux Mint y derivadas:

  ```bash
  sudo apt install ./aidycexplorer_2.1.0_amd64.deb
  ```

  Instala también GTK, GStreamer y (recomendado) sus complementos para el reproductor.
  Se quita con `sudo apt remove aidycexplorer`.

- `aidycexplorer-<versión>-x86_64.tar.gz` para cualquier Linux (Fedora, Arch, openSUSE…):

  ```bash
  tar xf aidycexplorer-2.1.0-x86_64.tar.gz
  cd aidycexplorer-2.1.0-x86_64
  ./install.sh            # solo tu usuario, en ~/.local (sin sudo)
  ./install.sh --system   # todos los usuarios, en /opt/aidyc (pide sudo)
  ./install.sh --default  # además, que abra las carpetas por defecto
  ```

  Se quita con `./uninstall.sh` (o `./uninstall.sh --system` si usaste `--system`).
  El instalador deja una copia en `~/.local/share/aidycexplorer/uninstall.sh`
  (o en `/opt/aidyc/aidycexplorer/` con `--system`).

Requisitos: GTK 4.12 o superior y GStreamer. Sin el complemento `playbin` (gst-plugins-base) los audios y
videos se abren con la aplicación del sistema; para ver video dentro del reproductor hace falta
además `gtk4paintablesink` (`gst-plugin-gtk4` en Arch, `gstreamer1.0-gtk4` en Debian).

### Desarrollo

Este repositorio es la única copia del código. AidyCOS no lo lleva dentro: al instalar o
actualizar el perfil descarga `main` de aquí, como hace con la barra Jugoo.

Para compilar tus cambios y reemplazar la versión que tienes instalada, desde esta carpeta:

```bash
./install.sh             # compila y reemplaza ~/.local/bin/aidycexplorer
./install.sh --no-deps   # lo mismo, sin instalar dependencias (no pide sudo)
```

El atajo `Super+E` usa la versión nueva en cuanto cierres las ventanas abiertas del explorador.

Para probar sin instalar nada:

```bash
cargo run -- ~/Descargas
cargo test
./publicar.sh   # subir main y crear la release de la versión actual
```

Para compilar hacen falta las cabeceras de GTK 4 y GStreamer (`libgtk-4-dev` y
`libgstreamer1.0-dev` en Debian). `make-icons.py` solo se usa para regenerar los iconos.

Licencia MIT (ver `LICENSE`).
