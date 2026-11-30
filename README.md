<div align="center">

<img src="docs/img/banner.svg" alt="Nexo: chat, código e imágenes con varios proveedores de IA" width="100%">

<br>

![Versión](https://img.shields.io/badge/versión-0.0.4-8c9eff?style=flat-square)
![Plataforma](https://img.shields.io/badge/Windows-x64-1b1d23?style=flat-square)
![Rust](https://img.shields.io/badge/Rust-2024-b7410e?style=flat-square&logo=rust&logoColor=white)
![Interfaz](https://img.shields.io/badge/interfaz-GPUI-343945?style=flat-square)
![Estado](https://img.shields.io/badge/estado-en_desarrollo-d9a441?style=flat-square)

[Qué hace](#-qué-hace) · [Descargar](#-descargar) · [Primeros pasos](#-primeros-pasos) · [Permisos](#-permisos-del-modo-código) · [Tus datos](#-tus-datos) · [Compilar](#️-compilar)

</div>

---

**Nexo** reúne en una sola app de escritorio tus modelos de IA. Puedes usar tus claves API de **OpenAI**, **Anthropic**, **Google Gemini** y **OpenRouter**, o entrar con tu cuenta de **ChatGPT** o de **Google**. Es una aplicación nativa escrita en Rust, y las conversaciones se guardan en tu equipo.

<div align="center">
  <img src="docs/img/chat.png" alt="Modo Chat de Nexo" width="92%">
</div>

## ✨ Qué hace

### 💬 Chat

- Respuestas en directo, con registro ordenado de lo que está haciendo el modelo.
- **Espacios de trabajo** con sus propias instrucciones y herramientas.
- Búsqueda en todos tus chats.
- Adjuntos: imágenes, documentos y PDF.
- **Gráficos y tarjetas del tiempo** dibujados por la propia app, y generación de imágenes sin salir de la conversación.
- Indicador de contexto, compactado de conversaciones largas y panel de tareas.
- Editar o regenerar un mensaje. Sustituye lo que venía después: si hay más mensajes tuyos, pide confirmación, y si la respuesta nueva falla, recupera la conversación.

### 🧑‍💻 Código

Abre una carpeta y trabaja con un agente sobre tu proyecto.

- Lee, busca, edita archivos y ejecuta comandos.
- Revisa cada cambio como un **diff** y acéptalo entero o por bloques.
- **Revierte** lo que el agente haya cambiado.
- Panel de **git** con los cambios, el diff de cada archivo, commit y mensaje propuesto por la IA.
- Salida de los comandos en directo y botón para detenerlos.
- Cita archivos con `@ruta/al/archivo`.
- Sigue las instrucciones del proyecto: usa el primero que encuentre entre `AGENTS.md`, `NEXO.md`, `CLAUDE.md` y `.github/copilot-instructions.md`.

> Las herramientas del agente dependen del proveedor. Con la cuenta de ChatGPT o de Google, trabajan las de Codex o Antigravity.

<div align="center">
  <img src="docs/img/codigo.png" alt="Modo Código de Nexo" width="92%">
</div>

### 🎨 Imágenes

- Galería con búsqueda por prompt o modelo, y favoritas.
- Orientación, cantidad, estilos y lo que quieres evitar.
- Imágenes de referencia, cambios sobre una **zona pintada** y ampliación, según lo que admita cada modelo.
- **Mejorar prompt** con IA.

<div align="center">
  <img src="docs/img/imagenes.png" alt="Modo Imágenes de Nexo" width="92%">
</div>

### 📊 Gasto

Tokens de cada respuesta y coste estimado, por día, modelo y modo. Los precios salen del catálogo de OpenRouter y puedes fijar los tuyos. El coste es **orientativo** y no incluye el de las imágenes. Lo que consumes con una cuenta aparece como incluido en tu plan.

<div align="center">
  <img src="docs/img/gasto.png" alt="Panel de gasto de Nexo" width="92%">
</div>

## 📦 Descargar

1. Entra en **[Releases](https://github.com/DeMaarco/Nexo/releases/latest)**.
2. Descarga el `.zip` de Windows x64.
3. Descomprímelo y abre `nexo.exe`. No tiene instalador.

Si al abrirlo falta `vcruntime140.dll`, instala el [Visual C++ Redistributable x64](https://aka.ms/vs/17/release/vc_redist.x64.exe) de Microsoft.

> [!NOTE]
> El ejecutable no está firmado, así que Windows SmartScreen puede avisarte la primera vez. En la release tienes el SHA-256 para comprobar la descarga.

## 🚀 Primeros pasos

Abre **Ajustes** (el engranaje) y conecta al menos un proveedor.

| Proveedor | Qué necesitas |
|---|---|
| OpenAI, Anthropic, Google Gemini, OpenRouter | Una clave API del proveedor. Se factura aparte, por uso |
| Cuenta de **ChatGPT** | El [Codex oficial de OpenAI](https://github.com/openai/codex) instalado, con `codex.exe` en el `PATH` |
| Cuenta de **Google** | **Antigravity CLI** (`agy`) de Google instalado |

Con las cuentas de ChatGPT y Google, el inicio de sesión lo gestionan las herramientas oficiales. **Nexo no guarda esas credenciales.** Qué modelos y cuánto uso tienes depende de tu plan.

Para el panel de cambios del Modo Código necesitas además [Git](https://git-scm.com/).

## 🔐 Permisos del Modo Código

Tú eliges cuánta libertad tiene el agente:

| Modo | Qué hace sin preguntar |
|---|---|
| **Plan** | Solo investiga y propone un plan. Edita cuando lo apruebas |
| **Preguntar** | Pide permiso para cada cambio y cada comando. Solo quedan fuera los comandos que hayas permitido siempre |
| **Supervisado** | Edita dentro del proyecto. Los comandos y la red piden permiso, salvo consultas sencillas |
| **Libre** | No pregunta nada. Úsalo solo en proyectos de confianza |

Las «consultas sencillas» son una lista corta: listados sin argumentos, versiones de `node` y `python`, y algunas consultas de `git` en repositorios corrientes. La tabla describe el agente propio de Nexo. Con las cuentas de ChatGPT y Google, parte de las decisiones las toman Codex y Antigravity.

> [!WARNING]
> Nexo está en desarrollo y estas protecciones **no son un entorno aislado**. Lee cada comando antes de aprobarlo, trabaja con git para poder deshacer cambios y no abras con el agente proyectos en los que no confíes.

## 🗂️ Tus datos

| Qué | Dónde |
|---|---|
| Imágenes, artefactos y adjuntos | `Documentos\Nexo\` |
| Conversaciones, ajustes y claves API | `%LOCALAPPDATA%\Nexo\Nexo\data\app_data.db` |

> [!IMPORTANT]
> Las claves API se guardan **sin cifrar** en esa base de datos. No la compartas ni la subas a ningún sitio.

Lo que escribes y adjuntas se envía al proveedor que elijas, con sus propias condiciones. En el Modo Código eso incluye los archivos que lea el agente.

## 🛠️ Compilar

Necesitas Windows, [Rust](https://rustup.rs/) con soporte para la edición 2024 y las herramientas de compilación de C++ de Visual Studio con el SDK de Windows.

```powershell
git clone https://github.com/DeMaarco/Nexo.git
```

```powershell
cd Nexo
```

```powershell
cargo run --release
```

Para pasar las pruebas (algunas usan `git`):

```powershell
cargo test
```

### Estructura

```text
src/
├── providers/   Proveedores: claves API, Codex y Antigravity
├── tools/       Herramientas del agente y política de comandos
├── workspace/   Archivos, git, adjuntos y puntos de restauración
├── db/          SQLite: conversaciones, ajustes y búsqueda
└── ui/          Interfaz en GPUI
```

La especificación original del proyecto está en [`Proyecto.md`](Proyecto.md).

## 🙌 Créditos

- Interfaz con [GPUI](https://crates.io/crates/gpui), el framework de [Zed](https://zed.dev/).
- Tipografía [Geist](assets/fonts/LICENSE-Geist.txt).
- Iconos [Phosphor](assets/icons/LICENSE-Phosphor.txt).

<div align="center">
<sub>El proyecto todavía no tiene licencia publicada.</sub>
</div>
