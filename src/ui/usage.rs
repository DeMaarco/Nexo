//! Aviso de que las respuestas se pagan con el plan de ChatGPT, con el enlace
//! para gestionar su uso (OpenAI no ofrece consultar los límites desde fuera),
//! y el anillo de progreso del medidor de contexto.

use gpui::{
    App, Context, Entity, Hsla, PathBuilder, Rgba, SharedString, Window, canvas, div, point,
    prelude::*, px,
};

use crate::db::models::ProviderKind;
use crate::providers::chatgpt::USAGE_URL;
use crate::ui::app_shell::{ModelSelection, theme, tooltip};

/// Enlace «Gestionar uso» a la página del plan.
pub fn manage_usage_link(id: impl Into<SharedString>) -> impl IntoElement {
    div()
        .id(id.into())
        .px(px(6.))
        .h(px(22.))
        .flex()
        .items_center()
        .rounded(px(theme::RADIUS_SM))
        .cursor_pointer()
        .text_size(px(12.))
        .text_color(theme::accent())
        .hover(|s| s.bg(theme::raised()))
        .tooltip(tooltip(
            "Abre los ajustes de uso de ChatGPT en el navegador",
        ))
        .child("Gestionar uso")
        .on_click(|_, _, cx: &mut App| cx.open_url(USAGE_URL))
}

/// Aviso junto al selector de modelo, sólo mientras está elegido ChatGPT.
pub struct PlanBadge {
    id: &'static str,
    selection: Entity<ModelSelection>,
}

impl PlanBadge {
    pub fn new(
        id: &'static str,
        selection: Entity<ModelSelection>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&selection, |_, _, cx| cx.notify()).detach();
        Self { id, selection }
    }
}

impl Render for PlanBadge {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.selection.read(cx).provider != Some(ProviderKind::ChatGpt) {
            return div();
        }
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(4.))
            .child(div().w(px(1.)).h(px(14.)).mx(px(2.)).bg(theme::border()))
            .child(
                div()
                    .px(px(4.))
                    .text_size(px(12.))
                    .text_color(theme::muted())
                    .child("Usando tu plan de ChatGPT"),
            )
            .child(manage_usage_link(self.id))
    }
}

/// Anillo de progreso de 16 px dibujado como polilínea.
pub fn progress_ring(ratio: f32, color: Rgba) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let side = if bounds.size.width < bounds.size.height {
                bounds.size.width
            } else {
                bounds.size.height
            };
            let center = point(
                bounds.origin.x + bounds.size.width / 2.,
                bounds.origin.y + bounds.size.height / 2.,
            );
            let radius = side / 2. - px(1.5);
            let arc = |to: f32| {
                let steps = ((to * 48.).ceil() as usize).max(2);
                let mut builder = PathBuilder::stroke(px(2.));
                for i in 0..=steps {
                    let angle = -std::f32::consts::FRAC_PI_2
                        + to * std::f32::consts::TAU * i as f32 / steps as f32;
                    let p = point(
                        center.x + radius * angle.cos(),
                        center.y + radius * angle.sin(),
                    );
                    if i == 0 {
                        builder.move_to(p);
                    } else {
                        builder.line_to(p);
                    }
                }
                builder.build().ok()
            };
            if let Some(track) = arc(1.) {
                window.paint_path(track, Hsla::from(theme::border_strong()));
            }
            if ratio > 0.005
                && let Some(fill) = arc(ratio.min(1.))
            {
                window.paint_path(fill, Hsla::from(color));
            }
        },
    )
    .size(px(16.))
}
