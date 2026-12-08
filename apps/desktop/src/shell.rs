use std::path::PathBuf;

use gpui::{App, Context, Entity, Window, div, prelude::*};

use crate::{mute_panel::MutePanel, theme::ActiveTheme};

pub(crate) struct Shell {
    mute: Entity<MutePanel>,
}

impl Shell {
    pub(crate) fn new(source: Option<PathBuf>, window: &mut Window, cx: &mut App) -> Self {
        let mute = cx.new(|cx| {
            let mut panel = MutePanel::new(cx);
            panel.focus(window);
            if let Some(path) = source {
                panel.load(path, cx);
            }
            panel
        });
        Self { mute }
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let colors = window.theme().colors;
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(colors.background)
            .text_color(colors.foreground)
            .child(self.mute.clone())
    }
}
