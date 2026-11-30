//! Final de una respuesta en streaming. Sólo está completa si llega el evento
//! final del proveedor con un motivo de parada normal; si no, es un error y no
//! se entrega ninguna de sus llamadas a herramientas.

use std::ops::ControlFlow;

use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};

use super::{SseEvent, StreamEvent, ToolCall};

pub(crate) const TOKEN_LIMIT: &str =
    "La respuesta se cortó al llegar al límite de tokens de salida";
pub(crate) const CONTEXT_LIMIT: &str =
    "La respuesta se cortó porque se llenó la ventana de contexto del modelo";
pub(crate) const SAFETY_FILTER: &str = "El filtro de seguridad del proveedor cortó la respuesta";
pub(crate) const REFUSAL: &str = "El modelo no quiso responder a este mensaje";
const CLOSED_EARLY: &str = "La conexión se cerró antes de que terminara la respuesta";

/// Por qué una respuesta no está completa.
#[derive(Debug)]
pub(crate) enum Failure {
    /// No llegó el evento final.
    Unfinished,
    /// El motivo, ya redactado para el usuario.
    Reason(String),
}

/// Traduce los eventos SSE de un proveedor.
pub(crate) trait SseDecoder: Send + 'static {
    /// Procesa un evento y añade a `out` lo que ya se puede entregar. `Break`
    /// cuando no hay que leer más.
    fn event(&mut self, data: &str, out: &mut Vec<StreamEvent>) -> ControlFlow<()>;

    /// Cierra la respuesta: añade a `out` lo que quede (el uso) y devuelve las
    /// llamadas a herramientas sólo si llegó entera.
    fn finish(self, out: &mut Vec<StreamEvent>) -> Result<Vec<ToolCall>, Failure>;
}

/// Convierte los eventos SSE en `StreamEvent`. Acaba siempre en `Done`, con las
/// llamadas a herramientas o con un `Error` delante, nunca con las dos cosas.
pub(crate) fn decode<D: SseDecoder>(
    mut events: BoxStream<'static, Result<SseEvent, String>>,
    mut decoder: D,
) -> BoxStream<'static, StreamEvent> {
    Box::pin(async_stream::stream! {
        let mut transport = None;
        let mut out = Vec::new();
        while let Some(event) = events.next().await {
            let flow = match event {
                Ok(event) => decoder.event(&event.data, &mut out),
                Err(e) => {
                    transport = Some(e);
                    ControlFlow::Break(())
                }
            };
            for event in out.drain(..) {
                yield event;
            }
            if flow.is_break() {
                break;
            }
        }
        let result = decoder.finish(&mut out);
        for event in out {
            yield event;
        }
        match result {
            Ok(calls) => {
                for call in calls {
                    yield StreamEvent::ToolCall(call);
                }
            }
            Err(Failure::Reason(reason)) => yield StreamEvent::Error(reason),
            // Un error de red sólo importa si faltaba el final.
            Err(Failure::Unfinished) => yield StreamEvent::Error(match transport {
                Some(e) => format!("{CLOSED_EARLY} ({e})"),
                None => CLOSED_EARLY.to_string(),
            }),
        }
        yield StreamEvent::Done;
    })
}

/// Error que el proveedor envía a mitad de la respuesta.
pub(crate) fn provider_error(message: &str) -> String {
    format!("El proveedor interrumpió la respuesta: {message}")
}

pub(crate) fn unknown_reason(reason: &str) -> String {
    format!("La respuesta no se completó (motivo: {reason})")
}

pub(crate) fn missing_reason() -> Failure {
    Failure::Reason("La respuesta terminó sin indicar el motivo y puede estar incompleta".into())
}

pub(crate) fn cut_call(name: &str) -> Failure {
    Failure::Reason(format!(
        "La llamada a la herramienta «{name}» llegó cortada; no se ha ejecutado ninguna"
    ))
}

pub(crate) fn invalid_call(name: &str) -> Failure {
    Failure::Reason(if name.is_empty() {
        "El modelo pidió una herramienta sin nombre; no se ha ejecutado ninguna".into()
    } else {
        format!(
            "El modelo envió argumentos no válidos para la herramienta «{name}»; \
             no se ha ejecutado ninguna"
        )
    })
}

/// Llamada cuyos argumentos llegan como texto. Sin texto, no lleva ninguno;
/// cualquier otra cosa que no sea un objeto JSON no se puede ejecutar.
pub(crate) fn text_call(id: String, name: String, raw: &str) -> Result<ToolCall, Failure> {
    let arguments = if raw.trim().is_empty() {
        Some(json!({}))
    } else {
        serde_json::from_str::<Value>(raw).ok().filter(Value::is_object)
    };
    match arguments {
        Some(arguments) if !name.is_empty() => Ok(ToolCall {
            id,
            name,
            arguments,
            thought_signature: None,
        }),
        _ => Err(invalid_call(&name)),
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use crate::providers::TokenUsage;

    /// Lo que recibe quien consume el stream.
    #[derive(Debug, Default)]
    pub(crate) struct Reply {
        pub text: String,
        pub calls: Vec<ToolCall>,
        pub usage: Vec<TokenUsage>,
        pub error: Option<String>,
    }

    impl Reply {
        /// El motivo del fallo; comprueba que no se entrega ninguna llamada.
        pub fn failure(&self) -> &str {
            assert!(self.calls.is_empty(), "se entregan llamadas: {self:?}");
            self.error.as_deref().expect("se da por completa")
        }

        pub fn complete(&self) -> &Self {
            assert_eq!(self.error, None);
            self
        }
    }

    /// Recoge un stream entero; comprueba que acaba en un único `Done`.
    pub(crate) async fn collect(stream: BoxStream<'static, StreamEvent>) -> Reply {
        let events: Vec<StreamEvent> = stream.collect().await;
        let done = events.iter().position(|e| matches!(e, StreamEvent::Done));
        assert_eq!(done, Some(events.len() - 1), "{events:?}");
        let mut reply = Reply::default();
        for event in events {
            match event {
                StreamEvent::TextDelta(delta) => reply.text.push_str(&delta),
                StreamEvent::ToolCall(call) => reply.calls.push(call),
                StreamEvent::Usage(usage) => reply.usage.push(usage),
                StreamEvent::Error(error) => {
                    assert_eq!(reply.error.replace(error), None, "dos errores");
                }
                StreamEvent::Done => {}
            }
        }
        reply
    }

    fn run_events<D: SseDecoder>(decoder: D, events: Vec<Result<SseEvent, String>>) -> Reply {
        let stream = decode(Box::pin(futures::stream::iter(events)), decoder);
        futures::executor::block_on(collect(stream))
    }

    fn sse(data: &[&str]) -> Vec<Result<SseEvent, String>> {
        data.iter()
            .map(|data| {
                Ok(SseEvent {
                    data: data.to_string(),
                })
            })
            .collect()
    }

    /// La conexión se cierra limpiamente tras estos eventos.
    pub(crate) fn run<D: SseDecoder>(decoder: D, data: &[&str]) -> Reply {
        run_events(decoder, sse(data))
    }

    /// La conexión se cae con un error tras estos eventos.
    pub(crate) fn run_dropped<D: SseDecoder>(decoder: D, data: &[&str], error: &str) -> Reply {
        let mut events = sse(data);
        events.push(Err(error.to_string()));
        run_events(decoder, events)
    }
}
