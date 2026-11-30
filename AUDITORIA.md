# Auditoría de errores de Nexo

Fecha: 2026-11-30 · Versión 0.0.4 (commit a1e74cb). La auditoría describe ese commit. Después se han arreglado los permisos (commit f170b0e, subido) y la pérdida de datos (**sin commit todavía**): ver las dos secciones «Estado de los arreglos».

> **No subas este archivo a GitHub mientras los fallos de seguridad sigan abiertos.** No está en ningún commit.

## Cómo leerlo

- ✅ Lo he comprobado yo leyendo el código.
- ◻ Lo encontró un revisor; no lo he vuelto a comprobar.
- ❓ Probable: hace falta probarlo con la app en marcha.

Ningún fallo se ha reproducido dentro de la app. La única prueba extra fue pasar tres comandos por el analizador de Windows PowerShell, sin ejecutarlos: confirmó que `Remove-Item` se ejecutaría como comando aparte. Las rutas son relativas a `src/`.

**Mientras no se prueben los arreglos dentro de la app:** lee el comando entero antes de aprobarlo y ten cuidado con los proyectos descargados de terceros.

## Estado de los arreglos (commit f170b0e)

58 de 58 tests pasan, la compilación de publicación termina y Clippy da 5 avisos de estilo. **Nada se ha probado dentro de la app.**

**Cambio de diseño en A1, A2 y A5.** El primer arreglo analizaba el texto del comando y un revisor lo rompió. El fallo más grave: `echo --%,a '|Remove-Item … #'` ejecutaba cualquier cosa sin preguntar. Se ha quitado el analizador. Sin preguntar solo se ejecutan:

- `ls`, `dir`, `gci`, `pwd` y similares, sin argumentos;
- `git status`, `diff`, `log`, `show`, `branch` y `ls-files`, con opciones de una lista fija, sin rutas, y solo si el repositorio es corriente;
- `node`, `python` y `py` con `--version`.

Solo admiten letras sin tildes, números, espacios y guiones. Todo lo demás pregunta en «Auto» y «Preguntar» y se rechaza en «Plan». Para leer y buscar, el agente tiene sus propias herramientas, que no piden permiso. **A cambio:** `cat`, `rg` o `cargo` por `run_command` ahora piden permiso. Esta segunda versión **no la ha revisado nadie más**.

| Id | Estado | Qué se ha hecho / qué falta |
|----|--------|-----------------------------|
| A1 | Arreglado, con tests | Lista mínima de comandos sin preguntar |
| A2 | Arreglado, con tests | Igual que A1 |
| A3 | Arreglado, con tests | Sin distinguir mayúsculas; también puntos o espacios finales y `:`; `.git` protegido sea archivo o carpeta |
| A4 | Arreglado en las lecturas, con tests y git real | Anulados fsmonitor, hooks, diff externo, textconv, filtros del repositorio y submódulos. El botón de commit se comporta como git normal (ver abajo) |
| A5 | Parcial | Leer fuera del proyecto por comandos y descargar ahora preguntan. **Las claves API siguen sin cifrar** |
| A6 | Arreglado, con tests | En «Plan» no se compila ni con `diagnostics`; en «Auto» pide permiso |
| A7 | Arreglado, con tests; sin probar con `agy` | Solo se aprueba solo lo que tiene todas sus rutas dentro del proyecto; nunca se envía `allow_always`. En Chat se deniega todo salvo «think» (puede que también la búsqueda web) |
| A8 | Arreglado, con tests | La regla es el comando exacto; no hay botón para comandos compuestos; en «Plan» no cuentan las reglas |
| A9 | Cambiado, con test; sin probar con Codex | La política va en cada `turn/start` (el esquema de Codex 0.153.4 lo admite) |
| A10 | Pendiente | |
| A11 | Parcial | Ya no sigue redirecciones a otro sitio. Faltan las IP privadas y el límite de memoria |
| A12 | Parcial, sin probar con enlaces reales | Se rechazan enlaces rotos y se valida el destino real al escribir. Falta revisar el recorrido de carpetas |

**Fallos nuevos encontrados al arreglar (ya corregidos):**

- Con la configuración principal limpia, `git status` y `git diff` ejecutaban programas definidos en un **submódulo**. Reproducido con git real.
- Un `.git` en forma de archivo podía redirigir git a otro repositorio.
- Las rutas de red (`\\equipo\recurso`, también escritas `\/equipo`) llegaban a consultarse antes de rechazarse. Eso contacta con el otro equipo y puede enviarle las credenciales de Windows.

**Lo que sigue abierto:**

- `git diff` y `git log -p` muestran sin preguntar el contenido de un `.env` si está versionado.
- El commit desde Nexo ejecuta los hooks, filtros y submódulos del repositorio, como lo haría git. No lo uses en un proyecto en el que no confíes.

## Estado de los arreglos · pérdida de datos (sin commit)

64 de 64 tests pasan, la compilación de publicación termina, Clippy da los mismos 5 avisos de estilo y la app arranca y se cierra sin errores, también con dos ventanas a la vez. **Ninguno de los arreglos se ha probado usando la app:** el aviso de confirmación, la vuelta atrás y el borrado en la galería no se han visto en pantalla, y no se ha hecho ninguna petición real a un proveedor.

| Id | Estado | Qué se ha hecho / qué falta |
|----|--------|-----------------------------|
| B1 | Arreglado, con tests de la base de datos; la interfaz, sin probar | Pide confirmación si hay mensajes tuyos posteriores. Lo sustituido se guarda hasta que llega la respuesta nueva. Vuelve si falla, si detienes antes de que haya texto o si la app se cierra. El texto editado regresa al editor. **Limitación: C5** |
| B2 | Arreglado, con test | Las llamadas de una respuesta fallida se descartan. Al reconstruir el historial se completan los resultados que falten y se quitan los sueltos |
| B3 | Arreglado, con test del orden de llegada; sin probar con `agy` | Se leen los avisos pendientes antes de dar el turno por terminado, también en títulos y resúmenes |
| B4 | Arreglado, con test | Solo se editan archivos en UTF-8 válido; los demás se rechazan sin tocarlos. Leerlos sigue permitido |
| B5 | Arreglado, con test | Se vuelve a comparar justo antes de escribir. Queda el instante entre comparar y escribir |
| B6 | Arreglado, con test | Sin punto de restauración no se escribe y nunca se pisa uno anterior. Los identificadores repetidos se cambian. «Revertir» compara byte a byte |
| B7 | Arreglado, con test; la interfaz, sin probar | Si un chat usa el archivo, la imagen solo sale de la galería. Si no se puede borrar, se queda y se muestra el error |

B4 a B6 cubren las herramientas de edición de Nexo. Con las cuentas de ChatGPT y Google, los archivos los escriben Codex y Antigravity.

**Revisión independiente** de los cambios: no encontró fallos nuevos en B2, B3, B4, B6 ni B7. En B5 señaló el mismo instante de la tabla. En B1 encontró cinco; cuatro están corregidos (**las correcciones no las ha revisado nadie más**):

- Detener mientras el modelo pensaba o usaba una herramienta borraba los turnos posteriores.
- Abrir un segundo Nexo «recuperaba» una respuesta que el primero seguía escribiendo.
- El texto editado se perdía si la respuesta fallaba con otro chat en pantalla o al cerrar la app.
- Si fallaba la recuperación, el siguiente envío daba por buena la respuesta fallida.
- **Abierto (C5, anterior a estos cambios):** si el proveedor corta o bloquea una respuesta sin indicar error, cuenta como completa y sustituye a la anterior.

Otros límites de B1:

- Si detienes una respuesta que ya tiene texto, se queda la nueva.
- Con dos ventanas de Nexo sobre el mismo chat, enviar en una puede deshacer la respuesta que escribe la otra.

## Comprobaciones automáticas

Resultado en el momento de la auditoría (para el actual, ver arriba):

- 47 de 47 tests pasan.
- `cargo clippy --all-targets`: solo 6 avisos de estilo.
- Aviso de compatibilidad futura en la dependencia `proc-macro-error2` 2.0.1.
- Vulnerabilidades de dependencias: **sin revisar** (`cargo audit` no está instalado).

---

## Bloque 1 · Seguridad del Modo Código

En «Auto» y «Plan», un texto malicioso leído por el modelo (una web, un archivo) podría ejecutar comandos o sacar datos sin preguntarte.

| Id | Gravedad | Estado | Fallo | Arreglo |
|----|----------|--------|-------|---------|
| A1 | Crítico | ✅ | `echo (Remove-Item -Recurse -Force src)` cuenta como `echo` seguro; igual con un salto `\r` suelto. Con la regla «cargo run», `cargo run (…)` pasa incluso en Preguntar. `tools/code_harness.rs:340` | Analizar el árbol de PowerShell y aceptar solo comandos simples; como mínimo rechazar `( ) @ $ [ \r` |
| A2 | Crítico | ✅ | La lista «segura» admite `rg --pre` y `git grep -O` (ejecutan programas), `git log --output=` (escribe donde sea), `git branch -f`, y `.\git` o `.\x\ls.exe` (programas falsos creados en el proyecto). `code_harness.rs:327-396` | No admitir rutas como programa; lista de opciones permitidas por programa |
| A3 | Crítico | ✅ | `.GIT/hooks/…` esquiva la exclusión de `.git` en archivos nuevos (la comparación distingue mayúsculas, Windows no). Git ejecutaría ese hook. `workspace/fs_guard.rs:27` | Comparar sin mayúsculas; rechazar puntos o espacios finales, `:` y nombres cortos 8.3 |
| A4 | Alto | ◻ | El `git` que lanza Nexo no anula `core.fsmonitor`, hooks ni diff externo: un proyecto ajeno podría ejecutar código al abrir el panel de cambios. `workspace/git.rs:46-65` | `-c core.fsmonitor=false`, `--no-ext-diff --no-textconv` |
| A5 | Alto | ✅ | `Get-Content`, `Select-String` o `gci env:` leen cualquier ruta (incluida la base de datos de Nexo y `.env`) sin preguntar, y `web_fetch` solo pregunta en «Preguntar»: se pueden sacar secretos. Las claves API están **sin cifrar** en SQLite (`db/mod.rs:16`). | Pedir aprobación para rutas externas, UNC, `env:` y `.env`; aprobar destinos de `web_fetch`; cifrar claves con DPAPI |
| A6 | Alto | ✅ | «Plan» permite `cargo build/test/fmt/clippy`, que ejecutan código del proyecto o modifican archivos (también `diagnostics`). En «Auto», editar un test o `build.rs` y compilar equivale a ejecutar cualquier cosa. `code_harness.rs:378` | En Plan, solo lectura; en Auto, pedir permiso para compilar y probar |
| A7 | Alto | ✅ | Google: `read`, `search` y `fetch` se aprueban siempre, también en Chat; en «Auto» una edición sin rutas se aprueba sola, y `C:\proj\..\fuera` cuenta como dentro del proyecto. `providers/antigravity.rs:652-751`. ◻ «Permitir siempre» envía `allow_always`, cuyo alcance decide `agy`. | Exigir rutas no vacías y normalizadas (incluidas las del diff), denegar en Chat, no enviar `allow_always` automáticamente |
| A8 | Alto | ✅ | «Permitir siempre» guarda de más: aprobar `git -C . status` crea la regla `git` (permite `push --force`); aprobar `python -c …` permite cualquier Python. Las reglas valen también en Plan. `code_harness.rs:400-414` | Guardar el comando exacto, excluir intérpretes, ignorar reglas en Plan |
| A9 | Alto | ❓ | Codex: el modo de permisos solo se envía al crear o reanudar el hilo, no en `turn/start` (✅). Si Codex ignora el cambio en un hilo ya cargado, pasar de «Libre» a «Plan» no tendría efecto (❓). `providers/codex.rs:784-889` | Enviar la política en cada `turn/start` (la documentación indica que lo admite) |
| A10 | Medio | ❓ | Chat con ChatGPT: la prohibición de ejecutar comandos está solo en el prompt; el sandbox es de solo lectura. Con extensiones activadas se cargan servidores MCP. `codex.rs:786` | Desactivar shell y MCP en Chat |
| A11 | Medio | ✅ | `web_fetch` acepta localhost y la red local, sigue redirecciones sin revisarlas y carga la respuesta entera en memoria antes de recortarla. `code_harness.rs:1506` | Bloquear IP privadas en cada salto; leer por partes con un límite |
| A12 | Medio | ◻ | Los enlaces simbólicos permiten leer o escribir fuera del proyecto. `fs_guard.rs:111-145`, `code_harness.rs:690` | Comprobar el enlace y su destino real |

## Bloque 2 · Pérdida o corrupción de datos

| Id | Gravedad | Estado | Fallo | Arreglo |
|----|----------|--------|-------|---------|
| B1 | Crítico | ✅ | **Editar o regenerar borra para siempre todos los turnos posteriores, sin confirmar**, y antes de saber si la nueva respuesta funciona. `ui/chat_view.rs:1160-1208, 3429`, `db/mod.rs:595` | Confirmar; borrar solo tras una respuesta válida (o crear una rama); una sola transacción |
| B2 | Crítico | ✅ | Si falla la respuesta o cierras la app durante una herramienta, queda una llamada sin resultado. Con proveedores por clave API, es probable que la conversación dé error 400 a partir de entonces. `providers/mod.rs:928-1129`, `openai.rs:436` | Al reconstruir el historial, añadir un resultado «interrumpido»; descartar llamadas a medias |
| B3 | Crítico | ✅ | Google: se puede cortar el final de la respuesta y guardarla como completa (el fin del turno se atiende antes que los mensajes en cola). Puede afectar a títulos y resúmenes. `antigravity.rs:1051, 1241` | Vaciar las notificaciones antes de terminar |
| B4 | Alto | ✅ | Editar un archivo que no es UTF-8 (p. ej. Windows-1252) estropea tildes y eñes de todo el archivo, y «Revertir» no lo recupera. `fs_guard.rs:168` | Exigir UTF-8 válido antes de escribir, o conservar bytes y codificación |
| B5 | Alto | ✅ | Si guardas el archivo en tu editor mientras decides una aprobación, «Aplicar» pisa tus cambios sin copia. `code_harness.rs:905-975` | Releer antes de escribir y abortar si cambió |
| B6 | Alto | ✅ | Si falla el guardado del punto de restauración, se edita igualmente. Su nombre es el ID que manda el proveedor: un ID repetido lo sobrescribiría (❓). `workspace/checkpoints.rs:100-141` | Abortar si falla; usar un nombre propio único |
| B7 | Alto | ✅ | Borrar una imagen de la galería borra el archivo que también usa el chat, e ignora errores de borrado. `ui/images_view.rs:957` | Comprobar referencias; informar del error |

## Bloque 3 · Errores de funcionamiento importantes

| Id | Estado | Fallo | Arreglo |
|----|--------|-------|---------|
| C1 | ✅ | **Gasto infla los tokens de ChatGPT**: en cada turno guarda el total acumulado del hilo. Tres turnos de 10k suman 60k en vez de 30k. `codex.rs:602, 1044, 1184` | Guardar la diferencia con el total anterior |
| C2 | ✅ | Cambiar el modo de permisos mientras trabaja no hace nada: la interfaz dice «Preguntar» y sigue en «Libre». `code_harness.rs:282`, `chat_view.rs:229` | Aplicar el cambio en vivo o bloquear el selector |
| C3 | ◻ | Abrir otra carpeta mientras el agente trabaja mezcla proyectos; una aprobación del proyecto A puede guardar su regla en B. `ui/code_view.rs:268-401` | Bloquear o detener antes de cambiar |
| C4 | ◻ (en parte ✅) | Detener un turno de Google o Codex puede fallar o dejar la sesión sucia, y el siguiente turno recibir cosas del anterior. `antigravity.rs:1040-1058`, `codex.rs:1136` | No enviar si ya se canceló; plazo fijo; descartar la sesión; filtrar por turno |
| C5 | ◻ | Respuestas cortadas o bloqueadas (límite de tokens, filtro, conexión cerrada) se dan por completas; los argumentos inválidos de una herramienta se ejecutan como `{}`. `anthropic.rs:95-155`, `openai.rs:409`, `gemini.rs:106`, `antigravity.rs:1187` | Exigir evento final, avisar del motivo y no ejecutar llamadas cortadas |
| C6 | ✅ Codex, ◻ Google | Un turno que falla al empezar deja un mensaje vacío y marca lo anterior como ya conocido: el siguiente puede ir sin instrucciones o historial. `codex.rs:862-889`, `antigravity.rs:1196` | Marcar como enviado solo cuando se acepte |
| C7 | ✅ | Google: tras caducar la sesión o cancelar el inicio de sesión, al reconectar aparece «Desconectada de Nexo» y hay que pulsar otra vez. `ui/settings_view.rs:874-979` | Guardar aparte la desconexión manual |
| C8 | ◻ | La galería carga todas las imágenes a resolución completa y no libera memoria (estimado: unos 800 MB con 200 imágenes). `images_view.rs:1136, 3196` | Miniaturas, caché limitada y pintar solo lo visible |
| C9 | ◻ | «Generar» y «Cancelar» son el mismo botón: un doble clic cancela y puede cobrarse igual. `images_view.rs:1656` | Separarlos |
| C10 | ◻ | El visor de imagen tapa los errores, lo que invita a repetir peticiones de pago. `images_view.rs:2308` | Mostrar el estado en el visor |

## Bloque 4 · Gravedad media (◻ salvo indicación)

| Id | Fallo | Arreglo |
|----|-------|---------|
| M1 | Peticiones a Codex y Antigravity sin tiempo máximo; la preparación ignora «Detener»; un candado global bloquea la cancelación del inicio de sesión. `codex.rs:179-950`, `antigravity.rs:213-996` | Plazo por petición y cancelación |
| M2 | Las peticiones HTTP solo limitan la conexión; «Compactando…» puede colgarse sin poder cancelar. `providers/mod.rs:393-1029` | Límite de inactividad |
| M3 | Google: al reanudar no reenvía instrucciones e ignora si falla el cambio de modo; una sesión creada en Plan puede seguir en Plan, o editar estando en Plan. `antigravity.rs:964-995` | Reenviar al cambiar; abortar si no se activa Plan |
| M4 | El límite de 12 pasos del agente termina sin avisar. `providers/mod.rs:1028` | Avisar y ofrecer continuar |
| M5 | Compactar no cambia un hilo reanudado de Codex; Google no se compacta solo. `mod.rs:1006`, `codex.rs:815` | Hilo nuevo con el resumen, u ocultar la opción |
| M6 | Al volver a Codex o Google se pierden resultados de herramientas y adjuntos de otros proveedores (en Codex, ✅ el filtro de mensajes de herramienta). `codex.rs:838`, `antigravity.rs:954` | Incluirlos recortados |
| M7 | Los mensajes se ordenan por hora local en texto: un cambio de hora o de zona desordena y hace que rebobinar corte mal. `db/mod.rs:175, 387, 709` | Ordenar por orden de inserción; guardar en UTC |
| M8 | Si la tarea del agente muere (p. ej. al leer un PDF), la interfaz se queda ocupada. `chat_view.rs:1134` | Limpiar el estado al cerrarse el canal; aislar el lector de PDF |
| M9 | Cerrar la app a mitad de respuesta la pierde (proveedores por clave API). `main.rs:150`, `mod.rs:1061` | Guardado parcial |
| M10 | Modo Código relee adjuntos y PDF en el hilo de la interfaz: congelaciones. `chat_view.rs:823` | Segundo plano y caché |
| M11 | Todo el hilo se reanaliza en cada fotograma mientras responde (impacto sin medir). `chat_view.rs:3718` | Guardar los bloques ya analizados |
| M12 | Errores y avisos aparecen en otra conversación. `chat_view.rs:1428` | Error por conversación |
| M13 | Gasto no incluye el coste de las imágenes. `ui/spending_view.rs:342` | Registrarlo o indicarlo |
| M14 | La máscara se ignora sin avisar si el modelo no la admite. `images_view.rs:429` | Bloquear o confirmar |
| M15 | Ajustes muestra las claves API en claro y copiables. `settings_view.rs:48` | Campo oculto |
| M16 | Un texto con saltos de línea en un campo de una línea puede cerrar la app en compilación de depuración. `app_shell.rs:486` | Quitar los saltos |
| M17 | El inicio de sesión de Codex no distingue intentos: una respuesta antigua pisa la nueva. `settings_view.rs:567` | Contador de intentos |
| M18 | Reactivar un proveedor no refresca los modelos; no se muestran errores al guardar Codex o Google. `settings_view.rs:154, 218` | Refrescar y mostrar |
| M19 | «Mejorar prompt» pisa lo que escribas mientras tanto; el historial de prompts guarda vacíos y pierde ediciones. `images_view.rs:372, 647` | Respetar la edición |
| M20 | Pueden quedar procesos vivos tras un comando y perderse su salida. `code_harness.rs:1112-1320` | Agrupar los procesos (Job Object) y conservar la salida parcial |

## Bloque 5 · Gravedad baja (◻)

- Los turnos detenidos o fallidos no registran consumo.
- Cancelar el inicio de sesión de Google mata el proceso compartido y corta otros turnos.
- Quedan adjuntos huérfanos en disco tras borrar o rebobinar (privacidad).
- Trabajo de disco en el hilo de la interfaz en Modo Código (lee todos los puntos de restauración recientes).
- La búsqueda retiene el candado de la base de datos mientras ordena resultados.
- El plan de tareas de un chat aparece en otro.
- Se puede deshacer o revertir mientras el agente edita.
- La máscara de imagen se construye en el hilo de la interfaz.
- Teclado: el cursor de composición (IME) se coloca mal y los emojis compuestos se parten.

---

## Mejoras del proyecto

1. **Arranque:** si falla la carpeta o la base de datos, la versión final se cierra sin ningún mensaje (`main.rs:110-115`). No encontré registro de errores. Añadir un diálogo de error y un registro.
2. **Integración continua:** no hay. Ejecutar tests y clippy en cada cambio evitaría regresiones.
3. **LICENSE:** falta. El README ya está.
4. **Dependencias:** instalar y pasar `cargo audit`.
5. **Tamaño de archivos:** conviene dividir `chat_view.rs` (unas 4000 líneas), `images_view.rs` (unas 3100) y `app_shell.rs` (unas 2300).
6. **`CLIENTCLIENTCLIENT`:** es una imagen PNG suelta en la raíz, sin seguimiento en git.

## Sin comprobar

- Ataques o fallos reproducidos dentro de la app.
- Vulnerabilidades de las dependencias.
- Qué rutas envía realmente `agy` al pedir permiso.
- Con cuenta de Google: Modo Código, «Detener» y reanudar tras reiniciar.

## Orden propuesto

1. **Permisos:** hecho en parte (ver «Estado de los arreglos»). Falta probarlo en la app.
2. **No perder datos:** hecho (ver «Estado de los arreglos · pérdida de datos»). Falta probarlo en la app.
3. **Fiabilidad:** C1 a C7. Es lo siguiente; empezar por C5, que limita el arreglo de B1.
4. **Resto:** C8 a C10, A10 a A12, bloque 4 por zonas, bloque 5 y mejoras del proyecto.
