# Entorno Virtual de Archivos

Aplicación de escritorio para Windows escrita en Rust. Permite organizar archivos locales en un tablero y descargar copias desde otro equipo de la red. Cada instancia funciona a la vez como servidor y cliente. La conexión se inicia escribiendo la dirección del otro equipo.

> **Antes de abrir la aplicación**  
> El servidor escucha en todas las interfaces IPv4 y usa HTTP sin cifrado ni autenticación. Cualquier equipo que pueda acceder al puerto puede consultar y descargar los archivos publicados mientras se comparte. Usa una red de confianza. **Cada inicio reactiva el uso compartido**, incluso si lo dejaste en pausa. Quita del tablero los archivos que no quieras volver a publicar.

## Compilar y ejecutar

Necesitas Windows, Rust estable con Cargo y soporte para la edición 2024. Para el destino MSVC instala las herramientas de compilación de Visual Studio con desarrollo de escritorio en C++ y el SDK de Windows. El proyecto usa directamente las API de Windows para procesos, adaptadores de red y firewall.

Abre PowerShell en la carpeta que contiene `Cargo.toml`. Comprueba las herramientas y ejecuta la versión de desarrollo.

```powershell
rustc --version
cargo --version
cargo run --locked
```

La primera compilación puede requerir Internet para descargar dependencias. La opción `--locked` exige que Cargo respete las versiones de `Cargo.lock`. Si ya tienes todas las dependencias en caché, puedes añadir `--offline`.

| Objetivo | Comando en PowerShell |
| --- | --- |
| Verificar el código sin generar el ejecutable final | `cargo check --locked` |
| Ejecutar las pruebas | `cargo test --locked` |
| Compilar en desarrollo | `cargo build --locked` |
| Compilar con optimizaciones | `cargo build --release --locked` |
| Compilar y abrir la versión optimizada | `cargo run --release --locked` |

### Script incluido

Ejecuta **uno** de estos comandos según el perfil que necesites.

| Comando | Ejecutable que abre |
| --- | --- |
| `.\build_run.bat` | `target\debug\entorno-virtual-archivos.exe` |
| `.\build_run.bat release` | `target\release\entorno-virtual-archivos.exe` |

El script cambia a la carpeta del proyecto, ejecuta `cargo build` con el perfil elegido, comprueba que exista el archivo y lo abre. Si falla, deja la consola en pausa para leer el error. El script presupone la carpeta de salida predeterminada y omite `--locked`. La compilación release oculta la consola de Windows.

## Compartir entre dos equipos

### Equipo A · Publicar archivos

1. Abre la aplicación y selecciona **Mi Escritorio (Compartir)**.
2. Pulsa **+ Agregar archivo...** o arrastra archivos desde el Explorador. Puedes seleccionar varios archivos. Las carpetas se rechazan.
3. Arrastra las tarjetas para organizarlas. Con clic derecho puedes **Copiar ruta en disco** o **Quitar del escritorio virtual**. Quitar una tarjeta conserva el archivo original.
4. Comprueba que aparezca **Compartiendo: Activo**. Pulsa ese control para pausar o reanudar la publicación.
5. Selecciona el adaptador de la red que compartes con B. Pulsa **Actualizar red** si cambiaste de conexión. Sitúa el puntero sobre la IP para ver el puerto activo. **Copiar IP** copia únicamente la dirección.
6. Mantén abierta la aplicación mientras el otro equipo consulta o descarga archivos.

### Equipo B · Descargar una copia

1. Abre **Explorar otra IP (Traer)**. Escribe la IP de A, por ejemplo `192.168.1.45`. Si A usa un puerto distinto de `45890`, incluye ambos valores, por ejemplo `192.168.1.45:50123`.
2. Pulsa **Conectar** o presiona Enter. El escritorio remoto es de solo lectura.
3. Haz clic derecho sobre una tarjeta disponible, elige **Traer a mi equipo...** y selecciona dónde guardar la copia. Elige un nombre libre para evitar reemplazar un archivo existente.
4. En **Transferencias hacia tu equipo** puedes cancelar una descarga o usar **Mostrar en carpeta** cuando termine. **Limpiar finalizadas** retira las entradas del panel.
5. Pulsa **Desconectar** para dejar de consultar A. El tablero local de B conserva su propio estado de publicación.

Los cambios posteriores en el original no se sincronizan con la copia descargada. Para obtener una versión nueva, vuelve a descargarla.

## Red y firewall

El servidor intenta abrir `0.0.0.0:45890` por TCP. Si falla, solicita al sistema un puerto libre. Usa la IP del adaptador para conectarte desde otro equipo. `0.0.0.0` es la dirección de escucha.

El panel de firewall muestra el comando antes de aplicarlo. La aplicación solicita elevación mediante UAC y utiliza PowerShell y `netsh`. Al aplicar la configuración elimina la regla llamada `EntornoVirtualArchivos` y crea otra para la ruta del ejecutable y el puerto actual. Los perfiles predeterminados son privado y dominio. La interfaz permite incluir el público.

Si cambias de debug a release, mueves el ejecutable o cambia el puerto, revisa la regla. La aplicación sigue usando HTTP aunque la entrada lleve el prefijo `https://`.

## Guía del código

| Archivo | Responsabilidad y puntos de entrada |
| --- | --- |
| [Cargo.toml](Cargo.toml) | Define el paquete, la edición de Rust, las dependencias y las utilidades de prueba. |
| [src/main.rs](src/main.rs) | Crea el entorno asíncrono Tokio, carga el tablero, inicia el servidor y abre la ventana eframe. |
| [src/model.rs](src/model.rs) | Define `HostRegistry`, los registros locales, los datos que recibe el cliente, las transferencias y las constantes del protocolo. |
| [src/host_watcher.rs](src/host_watcher.rs) | `run_host_watcher` revisa los archivos cada 3 segundos y solicita repintar la interfaz cuando detecta cambios. |
| [src/ui/mod.rs](src/ui/mod.rs) | `VirtualDesktopApp` dibuja los tableros con egui, procesa acciones, abre diálogos con rfd y recibe eventos de tareas en segundo plano. |
| [src/network/server.rs](src/network/server.rs) | `start_host_server` abre el puerto. `build_router` registra las rutas de Axum. `download_file` resuelve el UUID y transmite el contenido. |
| [src/network/client.rs](src/network/client.rs) | Normaliza la dirección, consulta el servidor con reqwest, procesa cambios y guarda descargas por bloques. |
| [src/network/wifi_ip.rs](src/network/wifi_ip.rs) | Detecta adaptadores IPv4 activos mediante ipconfig y prioriza Wi-Fi. |
| [src/network/firewall.rs](src/network/firewall.rs) | Consulta la regla de Windows, prepara el comando y gestiona la elevación. |

### Estado y persistencia

La interfaz, el servidor y el observador comparten el registro mediante `Arc<RwLock<HostRegistry>>`. Las consultas toman un bloqueo de lectura. Las modificaciones toman uno de escritura. El servidor obtiene el registro del archivo y libera el bloqueo antes de transmitir los datos.

Al agregar, mover o quitar tarjetas se guarda el tablero en `%LOCALAPPDATA%\EntornoVirtualArchivos\board.json`. Cada entrada contiene el UUID, la ruta local y la posición. Los archivos permanecen en su ubicación original. Para inspeccionar el tablero desde PowerShell después de guardarlo, ejecuta lo siguiente.

```powershell
Get-Content -Raw "$env:LOCALAPPDATA\EntornoVirtualArchivos\board.json" | ConvertFrom-Json
```

El JSON contiene rutas locales. Evita publicarlo junto al código. Si mueves un archivo, quita la referencia anterior y agrega la nueva ubicación. El observador actualiza la disponibilidad y los metadatos de las referencias existentes.

### Actualizaciones y transferencias

- El registro incrementa `revision` al cambiar el tablero o el estado de publicación. El cliente espera 2,5 segundos entre consultas y utiliza la revisión para evitar descargar la misma lista.
- Las tareas envían eventos `ClientEvent` a la interfaz. `drain_background_events` procesa los cambios de conexión y progreso.
- Para guardar `informe.pdf`, el cliente escribe primero `informe.pdf.part`. Al terminar, elimina el destino anterior si existe e intenta renombrar el temporal. Si el cambio de nombre falla, puede perderse el destino anterior. Al cancelar o fallar la descarga, intenta retirar el temporal.
- Pausar bloquea nuevas solicitudes de listado y descarga. Una transmisión ya iniciada puede continuar. Para interrumpirla desde el cliente usa **Cancelar**.

### API HTTP v1

Todas las rutas utilizan GET. El identificador de aplicación es `entorno-virtual-archivos` y la versión del protocolo es `1`.

| Ruta | Respuesta |
| --- | --- |
| `/api/v1/status` | JSON con `app`, `protocol_version`, `host_name`, `sharing_active` y `revision`. Sigue disponible en pausa. |
| `/api/v1/files` | JSON con `revision` y `files`. Cada archivo incluye UUID, nombre, extensión, tamaño, fecha de modificación, disponibilidad y posición. La ruta local queda fuera de la respuesta. |
| `/api/v1/files?since_rev=7` | Devuelve 204 sin cuerpo si la revisión actual es 7. Si cambió, devuelve la lista completa. |
| `/api/v1/files/{id}/download` | Transmite el archivo identificado por UUID. Devuelve 404 si falta y 423 si falla la apertura. |

En pausa, las rutas de listado y descarga devuelven 403. Para comprobar el servidor desde el propio equipo, ajusta el puerto al valor visible en la interfaz y ejecuta lo siguiente con la publicación activa.

```powershell
$base = 'http://127.0.0.1:45890/api/v1'
Invoke-RestMethod "$base/status"
$tablero = Invoke-RestMethod "$base/files"
$tablero.files | Format-Table id, name, size, available
```

### Personalizar el icono

![Icono de la ventana icon5](assets/icon5.png)

[assets/icon5.png](assets/icon5.png) es el archivo fuente del icono. En `src/main.rs`, `include_bytes!` incorpora el PNG durante la compilación. `eframe::icon_data::from_png_bytes` lo decodifica y `.with_icon(icon5)` lo asigna a la ventana. Para cambiarlo, sustituye el PNG y recompila. En Windows con MSVC, `build.rs` ajusta el icono a un máximo de 256 × 256 píxeles conservando sus proporciones y lo incrusta como recurso del ejecutable para que lo muestre el Explorador.

## Pruebas y diagnóstico

`cargo test --locked` cubre la normalización de direcciones, la ruta temporal, el rechazo de directorios, la detección de archivos eliminados y las respuestas del servidor con una descarga de prueba.

Para comprobar el flujo completo, comparte un archivo de prueba desde A y descárgalo en B. Ejecuta `Get-FileHash -Algorithm SHA256 .\prueba.txt` en la carpeta correspondiente de cada equipo y compara el campo `Hash`. Después pausa A, comprueba que el listado devuelve 403 y quita la tarjeta antes de cerrar. Al volver a abrir A, verifica que la tarjeta ya no aparece y que el original sigue en disco.

| Síntoma | Qué revisar |
| --- | --- |
| PowerShell no reconoce Cargo | Comprueba la instalación de Rust y abre una terminal nueva. |
| Falta `link.exe` al compilar | Revisa las herramientas C++ de Visual Studio y el SDK de Windows para MSVC. |
| El script no encuentra el ejecutable | Comprueba si `CARGO_TARGET_DIR` cambia la salida. Usa `cargo run --locked` para iniciar desde la ruta configurada. |
| El servidor responde localmente pero B no conecta | Verifica IP, puerto, perfil de red y regla de entrada. Desde B prueba `Test-NetConnection 192.168.1.45 -Port 45890` con los datos reales de A. |
| La tarjeta figura como no disponible | Comprueba que el original exista y sea accesible desde A. Espera el siguiente ciclo del observador. |
| La descarga falla al guardar | Comprueba el espacio libre y los permisos de escritura. Prueba una ruta nueva sin archivos homónimos ni temporales en uso. |
