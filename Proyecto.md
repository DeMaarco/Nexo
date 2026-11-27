# Especificación Técnica: App Local Multi-API en Rust + GPUI

## 1. Objetivo y Alcance del MVP
Construir una aplicación de escritorio nativa en **Rust + GPUI** (prioridad **Windows**, con arquitectura portable a **macOS** más adelante) que centralice las API keys locales del usuario para **OpenAI**, **Anthropic**, **Google Gemini** y **OpenRouter**.

La aplicación se apoya en **SQLite** local y una carpeta dedicada en `Documentos`, e integra **4 modos de trabajo** desde el MVP:
1. **Ajustes / Claves:** gestión local de API keys (texto plano en SQLite), test de conexión y selección de modelos por defecto (chat/código e imágenes).
2. **Modo Chat:** conversaciones con streaming en tiempo real, adjuntos (imágenes y documentos) y **artefactos multimodales nativos** disparados por el modelo mediante *tool calling* (generación de imágenes y gráficos nativos en GPUI).
3. **Modo Código:** apertura de carpetas locales con filtros de seguridad, adjuntos, visor de *diffs* con aprobación explícita y un **mini harness** de herramientas básicas (listar, buscar, leer, proponer ediciones y ejecutar comandos aprobados).
4. **Modo Imágenes:** generación dedicada con proveedores compatibles, guardado automático en `Documentos` y galería local con metadatos.

---

## 2. Stack y Dependencias (compatibles con Windows sin DLLs externas)
- **Interfaz:** `gpui` (versión estable compatible).
- **Async y Red:** `tokio` (`features = ["full"]`), `reqwest` (`features = ["json", "stream", "rustls-tls"]`, `default-features = false` para evitar dependencias de OpenSSL en Windows), `futures`, `async-stream`.
- **Puente GPUI ↔ Tokio:** `async-channel` o `flume` para enviar fragmentos de streaming, eventos de *tool calling* y errores desde el runtime de Tokio al hilo de UI de GPUI sin bloquear el renderizado.
- **Base de datos:** `rusqlite` (`features = ["bundled"]` para embeber SQLite en el binario).
- **Serialización, IDs y rutas:** `serde` (`derive`), `serde_json`, `uuid` (`v4`), `chrono`, `directories` (para resolver `Documentos` y el directorio de datos local en Windows/macOS).
- **Utilidades:**
  - `similar` (cálculo de *diffs* línea por línea en el Modo Código).
  - `base64` (codificación/decodificación de imágenes adjuntas y generadas).
  - `pdf-extract` (extracción de texto de documentos PDF adjuntos).
  - `ignore` o `walkdir` (recorrido de archivos respetando exclusiones).

---

## 3. Almacenamiento Local y Sistema de Archivos

### 3.1. Carpetas en `Documentos`
Al iniciar la aplicación por primera vez, se crea automáticamente `Documentos/<NombreApp>/` con tres subdirectorios:
- `imagenes/` — imágenes generadas tanto desde el **Modo Imágenes** como desde el **Modo Chat**.
- `artefactos/` — exportaciones de gráficos, tablas o archivos generados por el modelo.
- `adjuntos/` — copias o referencias organizadas de imágenes y documentos adjuntados en Chat y Código.

### 3.2. Base de Datos SQLite (`app_data.db`)
Ubicada en el directorio de datos local de la app (`directories::ProjectDirs`). Las API keys se almacenan en texto plano local por usuario.

```sql
CREATE TABLE IF NOT EXISTS provider_keys (
    provider TEXT PRIMARY KEY,          -- 'openai' | 'anthropic' | 'gemini' | 'openrouter'
    api_key TEXT NOT NULL,
    default_chat_model TEXT NOT NULL,
    default_image_model TEXT,           -- NULL si el proveedor no genera imágenes
    enabled INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS conversations (
    id TEXT PRIMARY KEY,
    mode TEXT NOT NULL,                 -- 'chat' | 'code'
    title TEXT NOT NULL,
    workspace_path TEXT,                -- Solo usado en modo 'code'
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS messages (
    id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL,
    role TEXT NOT NULL,                 -- 'system' | 'user' | 'assistant' | 'tool'
    content TEXT NOT NULL,
    provider TEXT,
    model TEXT,
    created_at TEXT NOT NULL,
    FOREIGN KEY (conversation_id) REFERENCES conversations(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS attachments (
    id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL,
    kind TEXT NOT NULL,                 -- 'image' | 'document'
    file_path TEXT NOT NULL,
    mime_type TEXT NOT NULL,
    FOREIGN KEY (message_id) REFERENCES messages(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS artifacts (
    id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL,
    kind TEXT NOT NULL,                 -- 'chart' | 'image' | 'file'
    title TEXT NOT NULL,
    payload_json TEXT,                  -- Especificación JSON para gráficos nativos
    file_path TEXT,                     -- Ruta local si es imagen o archivo guardado
    FOREIGN KEY (message_id) REFERENCES messages(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS generated_images (
    id TEXT PRIMARY KEY,
    prompt TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    file_path TEXT NOT NULL,
    width INTEGER,
    height INTEGER,
    created_at TEXT NOT NULL
);
```

---

## 4. Arquitectura de Módulos

```text
mi-app-gpui/
├── Cargo.toml
├── SPEC.md
└── src/
    ├── main.rs                  # Inicialización de GPUI, runtime Tokio, SQLite y carpetas
    ├── db/
    │   ├── mod.rs               # Conexión SQLite, migraciones y consultas CRUD
    │   └── models.rs            # Structs del dominio
    ├── providers/
    │   ├── mod.rs               # Trait LlmProvider, Capabilities y router multi-proveedor
    │   ├── openai.rs            # Chat/stream, visión, tool calling y generación de imágenes
    │   ├── anthropic.rs         # Chat/stream, visión y tool calling (supports_image_gen = false)
    │   ├── gemini.rs            # Chat/stream, visión, tool calling y generación de imágenes
    │   └── openrouter.rs        # Router unificado multi-modelo + soporte condicional de imagen
    ├── tools/
    │   ├── chat_artifacts.rs    # Ejecución de generate_image y render_native_chart
    │   └── code_harness.rs      # Mini harness: list_files, search_files, read_file, propose_edit, run_command
    ├── workspace/
    │   ├── fs_guard.rs          # Bloqueo a la raíz del proyecto e ignorados por defecto
    │   └── attachments.rs       # Lectura y preparación de imágenes (base64) y documentos (texto/PDF)
    └── ui/
        ├── app_shell.rs         # Ventana principal, sidebar de 4 modos y selector global de modelo
        ├── chat_view.rs         # Hilo de mensajes, adjuntos, streaming y tarjetas de artefactos
        ├── chart_canvas.rs      # Renderizado nativo en GPUI de gráficos (barras, líneas, tarta)
        ├── code_view.rs         # Árbol de archivos, visor de diffs con aprobar/rechazar y panel de comandos
        ├── images_view.rs       # Prompt de imagen, parámetros y galería desde Documentos/imagenes
        └── settings_view.rs     # Formulario de API keys, test de conexión y modelos por defecto
```

---

## 5. Proveedores y Capacidades
Cada proveedor implementa un trait común `LlmProvider` con metadatos explícitos de capacidad (`Capabilities`):
- `supports_streaming: bool`
- `supports_vision: bool`
- `supports_tools: bool`
- `supports_image_generation: bool`

| Proveedor | Chat / Stream | Visión (entrada) | Tool Calling | Generación de Imágenes |
| :--- | :---: | :---: | :---: | :---: |
| **OpenAI** | Sí | Sí | Sí | Sí |
| **Google Gemini** | Sí | Sí | Sí | Sí |
| **OpenRouter** | Sí | Según modelo | Sí | Según modelo |
| **Anthropic** | Sí | Sí | Sí | **No** |

**Regla de enrutamiento de imágenes:** en Ajustes el usuario define un proveedor/modelo por defecto para generación de imágenes. Si en el Modo Chat está usando Anthropic (o un modelo sin salida de imagen) y el modelo invoca `generate_image`, el router redirige esa llamada automáticamente al proveedor/modelo de imágenes configurado.

---

## 6. Contratos de Herramientas (Tool Calling)

### 6.1. Herramientas del Modo Chat
1. **`generate_image`**
   - **Parámetros:**
     ```json
     {
       "prompt": "string",
       "size": "1024x1024 | 1792x1024 | 1024x1792"
     }
     ```
   - **Flujo:** invoca al proveedor de imágenes configurado, guarda el archivo en `Documentos/<NombreApp>/imagenes/`, registra en `generated_images` y `artifacts`, y muestra la imagen directamente en el hilo del chat.

2. **`render_native_chart`**
   - **Parámetros:**
     ```json
     {
       "chart_type": "bar | line | pie",
       "title": "string",
       "labels": ["string"],
       "series": [
         {
           "name": "string",
           "values": [0.0]
         }
       ]
     }
     ```
   - **Flujo:** guarda la especificación JSON en `artifacts` y `chart_canvas.rs` renderiza el gráfico de forma nativa en GPUI dentro del mensaje del chat.

### 6.2. Mini Harness del Modo Código
**Seguridad (`fs_guard.rs`):** todas las rutas se canonicalizan y se valida que permanezcan estrictamente dentro de la carpeta abierta. Se excluyen por defecto `.git/`, `target/`, `node_modules/`, `.env` y archivos binarios.

1. **`list_files`** `{ "path": "string" }` — lista archivos visibles dentro del workspace.
2. **`search_files`** `{ "query": "string", "glob": "string (opcional)" }` — busca coincidencias de texto en el proyecto.
3. **`read_file`** `{ "path": "string", "start_line": "number (opcional)", "end_line": "number (opcional)" }` — lee contenido de un archivo permitido.
4. **`propose_edit`** `{ "path": "string", "new_content": "string", "reason": "string" }` — calcula un *diff* con `similar` y lo muestra en `code_view.rs`. **Nunca escribe en disco sin aprobación explícita del usuario.**
5. **`run_command`** `{ "command": "string" }` — solicita **aprobación explícita del usuario** en la UI antes de ejecutarse. Corre con `cwd` fijado a la carpeta abierta y *timeout* de 30 segundos, usando `powershell`/`cmd` en Windows (y `sh` en macOS).

---

## 7. Manejo de Adjuntos (Chat y Código)
- **Imágenes (`png`, `jpg`, `jpeg`, `webp`):** se copian/referencian en `Documentos/<NombreApp>/adjuntos/`, se codifican en base64 y se envían como bloques multimodales al proveedor activo.
- **Documentos (`txt`, `md`, `json`, `toml`, `rs`, `js`, `ts`, `py`, `csv`, `pdf`):** los archivos de texto/código se leen directamente; los PDF pasan por `pdf-extract` para inyectar su texto como contexto del turno.

---

## 8. Fases de Implementación (Verificación obligatoria con `cargo check`)
Implementar estrictamente en este orden, verificando que `cargo check` compile sin errores al finalizar cada fase:

- **Fase 1 — Base y Persistencia:** crear `Cargo.toml`, inicialización de carpetas en `Documentos`, módulo `db/` con migraciones SQLite y structs en `db/models.rs`.
- **Fase 2 — Capa de Proveedores:** implementar `LlmProvider`, `Capabilities` y los conectores de `openai.rs`, `anthropic.rs`, `gemini.rs` y `openrouter.rs` (chat, streaming, visión, tool calling y generación de imágenes).
- **Fase 3 — Shell GPUI y Ajustes:** levantar `app_shell.rs` con navegación entre los 4 modos, selector global de proveedor/modelo y `settings_view.rs` conectado a SQLite con test de conexión.
- **Fase 4 — Modo Chat y Artefactos Nativos:** construir `chat_view.rs` con streaming por canales Tokio→GPUI, soporte de adjuntos (imágenes y documentos), `generate_image` y `chart_canvas.rs` (barras, líneas y tarta).
- **Fase 5 — Modo Código y Mini Harness:** implementar `fs_guard.rs`, `code_harness.rs` y `code_view.rs` con explorador de archivos, visor de *diffs* con botones de aprobar/rechazar y panel de aprobación de comandos.
- **Fase 6 — Modo Imágenes:** construir `images_view.rs` con selector filtrado a proveedores compatibles, generación, guardado en `Documentos/<NombreApp>/imagenes/` y galería local leída desde SQLite.