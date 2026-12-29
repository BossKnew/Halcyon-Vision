<div align="center">

<img src="../icon.png" alt="Icono de Halcyon-Vision" width="120" height="120">

# Halcyon Vision

**Reproduce videos locales en Windows. También puedes ver y grabar en tiempo real la señal de una capturadora HDMI, una PS4 o una PS5.**

[![Versión – v1.0.0](https://img.shields.io/badge/version-v1.0.0-4146c4?style=for-the-badge&labelColor=313f53)](https://github.com/BossKnew/Halcyon-Vision/releases/tag/v1.0.0)
[![Plataforma – Windows 10 u 11 (x64)](https://img.shields.io/badge/platform-Windows%2010%20or%2011%20%28x64%29-814dbc?style=for-the-badge&labelColor=313f53)](#requirements)
[![Licencia – MIT](https://img.shields.io/badge/license-MIT-ff51a6?style=for-the-badge&labelColor=313f53)](../../LICENSE)

[English](../../README.md) | **[Español](README_es.md)** | [日本語](README_ja.md) | [简体中文](README_zh-Hans.md) | [繁體中文](README_zh-Hant.md)

</div>

<p align="center">
  <picture>
    <source media="(prefers-reduced-motion: reduce)" srcset="../media/halcyon-poster.jpg">
    <source type="image/avif" srcset="../media/halcyon-compare-6s.avif">
    <img src="../media/halcyon-compare-6s.webp" width="736" alt="Escenas de día y de noche en el juego. A la izquierda, la captura original a 30 FPS. A la derecha, Halcyon Vision a 60 FPS con renderizado neuronal.">
  </picture>
</p>

> [!NOTE]
> **Agradecimientos especiales**
>
> - **Pruebas y comentarios** — Eason Zhong
> - **Procesamiento de video** — Likely7 ([Veyra-NRVideo](https://github.com/Likely7/Veyra-NRVideo)), Daniil Sokolyuk ([video2dlssnr](https://github.com/DaniilSokolyuk/video2dlssnr/tree/v1.4.1)), gdd00 / LumeCraft Labs ([NGU-ce](https://github.com/LumeCraft-Labs/NGU-ce))
> - **Renderizado y generación de fotogramas** — ShortFuse y RankFTW (DLSS NR), Xchen991 ([RTX30-Broadcast-FrameGen](https://github.com/Xchen991/RTX30-Broadcast-FrameGen))
> - **Códecs y flujo óptico** — FFmpeg, VideoLAN, OpenCV y los [equipos de investigación de DIS y DeepFlow](../../THIRD_PARTY_NOTICES.md#special-thanks)

## ✨ Funciones principales

- Alterna en cualquier momento entre un **video local**, una **capturadora HDMI** y una **transmisión de PlayStation**.
- Para que el movimiento se vea más fluido, usa **Halcyon MEMC** (2×) o, si tu GPU es compatible, **NVIDIA VFG** o **Intel XeSS-FG** (hasta 4×).
- En el panel **HUD**, protege la retícula y los subtítulos para reducir las estelas durante la generación de fotogramas. También puedes reducir el parpadeo de las texturas finas.
- Si un filtro del juego da a la imagen un tono amarillo o azul muy marcado, activa el **balance de blancos automático** para recuperar colores más naturales.
- Reproduce videos HDR. Para aumentar la resolución de una fuente SDR, usa **RTX Video Super Resolution**, **AMD FSR 1** o **NVIDIA Image Scaling**.
- Con una GPU RTX compatible, selecciona **NR → Activar Renderizado Neuronal** para ajustar el nivel de detalle y el tono de la imagen. Activa **Flujo → Mostrar Flujo Óptico** para ver cómo se desplazan los objetos entre fotogramas.
- Las grabaciones incluyen el audio y el HUD del juego. Los controles y los indicadores de rendimiento de Halcyon quedan fuera de la grabación.

<a name="requirements"></a>

## 💻 Requisitos del sistema

- Windows 10 u 11 (x64) y una GPU compatible con Direct3D 12 y Shader Model 6.2.
- Para capturar una señal HDMI, conecta una capturadora. Para recibir video de una PS4 o PS5, enciende la consola, activa **Uso a distancia** y conéctala a la misma red local que tu PC.

## 🖥️ Compatibilidad de las GPU

| Función | NVIDIA | AMD | Intel |
| :--- | :---: | :---: | :---: |
| Halcyon MEMC | ✅ | ✅ | ✅ |
| NVIDIA VFG | RTX 30+ | ❌ | ❌ |
| Intel XeSS-FG | ✅ | ✅ | ✅ |
| Renderizado neuronal (DLSS NR) | RTX 20+ | ❌ | ❌ |
| RTX Video Super Resolution / RTX HDR | RTX 20+ | ❌ | ❌ |
| FSR 1 / NIS / NGU | ✅ | ✅ | ✅ |
| Balance de blancos automático / Protección del HUD | ✅ | ✅ | ✅ |
| Flujo óptico NVOFA | GTX 16+ | ❌ | ❌ |
| Flujo óptico FidelityFX / DIS | ✅ | ✅ | ✅ |
| NVIDIA Reflex | GTX 900+ | ❌ | ❌ |
| Códecs de hardware | NVENC | VCN | QSV |

> Las funciones disponibles y los multiplicadores de generación de fotogramas dependen de la GPU seleccionada, el controlador y las bibliotecas de ejecución instaladas. La frecuencia de actualización de la pantalla limita la cantidad de fotogramas que puedes ver por segundo.

## 📦 Primeros pasos

1. Si descargaste la versión portátil para Windows, extrae todo el contenido del archivo ZIP en una carpeta con permisos de escritura. Mantén juntos el ejecutable, los archivos DLL y la carpeta `runtime`. Si descargaste el código fuente, consulta [Compilar desde el código fuente](#build).
2. Ejecuta `Halcyon-Vision.exe` y elige una fuente en la vista previa. Para cambiar de fuente más adelante, abre el menú junto al nombre de Halcyon.
3. Presiona **F11** para ver el video en pantalla completa y **Esc** para salir de ese modo. Mueve el puntero para volver a ver los controles.

| Fuente | Cómo empezar |
| --- | --- |
| **Abrir Video** | Elige un archivo. Cambia la pista de audio en **Entrada → Pista de Audio** o usa el botón **×1.0** para ajustar la velocidad de reproducción. |
| **Capturadora** | En **Entrada**, selecciona el dispositivo y la entrada de audio. La primera vez, deja los ajustes de video en **Automático** y haz clic en **Iniciar Captura**. |
| **Transmisión PS** | Selecciona PS4 o PS5, escribe la dirección IPv4 privada de la consola y vincúlala. Elige el dispositivo en **Mando** y haz clic en **Iniciar**. |

<details>
<summary>Vincular una PlayStation en la red local</summary>

Si ya usas chiaki-ng, haz clic en **Importar** y abre el archivo de configuración que exportaste desde esa aplicación.

Para vincular la consola manualmente, introduce tu **ID de Cuenta** en formato numérico o Base64. En la consola, selecciona **Vincular dispositivo** en PS5 o **Agregar dispositivo** en PS4. Escribe en Halcyon el código de ocho dígitos que aparece en pantalla y haz clic en **Vincular**.

Halcyon guarda la vinculación de una sola consola para el usuario actual de Windows. Se conecta directamente por la red local sin necesidad de iniciar sesión en PSN. No compartas el archivo de configuración exportado.

</details>

## 🎮 Generación de fotogramas y eliminación de duplicados

Ambas funciones están desactivadas de forma predeterminada. Si el juego funciona a **30 FPS** y la capturadora envía una señal de **60 Hz**, selecciona **Cuadros → Fotogramas Repetidos → 60→30**. Después, activa la generación de fotogramas a **2×** para fijar el objetivo en 60 FPS. Si el juego funciona a 40 FPS y la captura es de 120 Hz, elige **120→40**. Al reproducir un archivo local, Halcyon respeta las marcas de tiempo del archivo.

Para cambiar de GPU, abre **Ajustes → Hardware → GPU de Cálculo**. El cambio se aplica la próxima vez que abras un video, inicies una captura o te conectes a una consola.

## 🎥 Grabación

En **Ajustes → Grabación**, elige la carpeta de destino y el formato. Cuando veas la imagen de la capturadora o de la consola, haz clic en **Iniciar grabación** en la esquina inferior izquierda. Para detener la grabación, haz clic en el temporizador.

| Formato | Códecs de video |
| --- | --- |
| MP4, MKV | H.264, HEVC, VP9 |
| MOV | H.264, HEVC |
| WebM | VP9 |

Al grabar, Halcyon convierte el video HDR a SDR (BT.709). Si una grabación se interrumpe, vuelve a seleccionar la carpeta de destino original y haz clic en **Reparar grabaciones**. Halcyon guarda los fragmentos recuperables en un archivo nuevo y conserva el original.

## 🌐 Idiomas de la interfaz

Abre el menú de idiomas junto a **Ajustes** para elegir entre alemán, inglés, español de América Latina, francés, italiano, japonés, coreano, portugués de Brasil, chino simplificado y chino tradicional.

## 💾 Configuración y archivos

Antes de actualizar, haz una copia de seguridad de tus grabaciones y de la configuración. Estas carpetas se encuentran en el mismo directorio que el ejecutable.

| Carpeta | Contenido |
| --- | --- |
| `data/` | Ajustes de reproducción, captura y grabación, caché del codificador y datos de vinculación de la consola protegidos por Windows |
| `recordings/` | Carpeta predeterminada para las grabaciones |
| `weights/` | Pesos de los modelos de madVR NGU que puedes importar por separado |

<a name="build"></a>

## 🛠️ Compilar desde el código fuente

Instala PowerShell 7.2 o posterior, Rust para x64 MSVC, las herramientas de compilación de Visual Studio para C++, el SDK de Windows y MSYS2 UCRT64. Sigue la [guía de compilación](../build.md) para preparar los SDK externos, los archivos de cabecera de Intel y el código fuente de FFmpeg. Ejecuta estos comandos desde la raíz del repositorio.

```powershell
pwsh -File .\build.ps1 -Action Build
.\target\release\halcyon-vision.exe
```

<details>
<summary>Ejecutar las pruebas y crear la versión portátil</summary>

Ejecuta `pwsh -File .\build.ps1 -Action Test` para iniciar el conjunto de pruebas predeterminado. Cuando estén disponibles todas las bibliotecas de ejecución y los avisos de licencia, ejecuta `pwsh -File .\build.ps1 -Action Package`. El script crea un archivo ZIP para Windows x64 en `dist/` y verifica su contenido.

</details>

## ⚖️ Licencia

La [licencia MIT](../../LICENSE) cubre el código original del reproductor, los sombreadores y los scripts de compilación de Halcyon-Vision. Quedan excluidos los iconos, los SDK de terceros, las bibliotecas de ejecución y los pesos de los modelos.

El programa auxiliar de PlayStation se ejecuta por separado y utiliza chiaki-ng bajo la licencia AGPL-3.0-only con la excepción de OpenSSL. Para obtener más información sobre este programa, sus parches y las demás dependencias, consulta los [avisos de terceros](../../THIRD_PARTY_NOTICES.md).
