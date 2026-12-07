use gpui::{App, Context, Entity, Window, div, prelude::*};

use crate::panels::{Browser, Inspector, Preview, Timeline};
use crate::theme::ActiveTheme;

// Panels are entities created once in `new`, not via `cx.new` inline in
// `render`, so each keeps its own state across renders instead of being
// torn down and rebuilt on every frame.
pub(crate) struct Shell {
    mute: Entity<crate::mute_panel::MutePanel>,
    show_mute: bool,
    browser: Entity<Browser>,
    preview: Entity<Preview>,
    inspector: Entity<Inspector>,
    timeline: Entity<Timeline>,
}

impl Shell {
    pub(crate) fn new(cx: &mut App) -> Self {
        Self {
            mute: cx.new(|cx| crate::mute_panel::MutePanel::new(cx)),
            show_mute: true,
            browser: cx.new(|_| Browser),
            preview: cx.new(|_| Preview),
            inspector: cx.new(|_| Inspector),
            timeline: cx.new(|_| Timeline),
        }
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = window.theme().colors;

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(colors.background)
            .text_color(colors.foreground)
            .child(
                div().p_2().child(
                    crate::components::Button::new(
                        "workspace",
                        if self.show_mute {
                            "返回编辑器"
                        } else {
                            "关键词静音"
                        },
                    )
                    .on_click(cx.listener(|ui, _, _, cx| {
                        ui.show_mute = !ui.show_mute;
                        cx.notify();
                    })),
                ),
            )
            .when(self.show_mute, |view| view.child(self.mute.clone()))
            .when(!self.show_mute, |view| {
                view.child(
                    div()
                        .flex()
                        .h_2_3()
                        .border_b_1()
                        .border_color(colors.border)
                        .child(self.browser.clone())
                        .child(self.preview.clone())
                        .child(self.inspector.clone()),
                )
                .child(self.timeline.clone())
            })
    }
}
