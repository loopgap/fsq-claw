//! Visual tokens and the small set of glyphs used by native chat.

use std::sync::{Arc, LazyLock};

use gpui::{
    App, BoxShadow, Context, Image, ImageFormat, Render, SharedString, Window, WindowAppearance,
    div, img, prelude::*, px, rgb, rgba, svg,
};

pub(super) const TARGET: f32 = 44.;
pub(super) const READING_WIDTH: f32 = 712.;

/// Match the Latin and Chinese serif faces without allocating per message.
pub(super) fn reading_font() -> gpui::Font {
    static FONT: LazyLock<gpui::Font> = LazyLock::new(|| gpui::Font {
        fallbacks: Some(gpui::FontFallbacks::from_fonts(vec![
            "STSong".into(),
            "Songti SC".into(),
            "SimSun".into(),
            "Noto Serif CJK SC".into(),
        ])),
        ..gpui::font("Times New Roman")
    });
    FONT.clone()
}

/// Appearance preference resolved from `config.gui.theme`.
///
/// `System` follows the OS window appearance; `Light`/`Dark` force a scheme.
/// All surface colors in the render tree resolve through the semantic tokens
/// on [`Theme`]; components must not reference raw color literals.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePreference {
    /// Resolve a raw `config.gui.theme` value. Unknown/empty values fall back
    /// to [`ThemePreference::System`].
    pub(super) fn from_config(value: &str) -> Self {
        match value.trim() {
            "light" => ThemePreference::Light,
            "dark" => ThemePreference::Dark,
            "system" | "" => ThemePreference::System,
            _ => ThemePreference::System,
        }
    }
}

/// Semantic color roles for the native surface. Every role is mapped to a
/// concrete palette by the active scheme; render code reads the role, never
/// a hex literal.
#[derive(Clone, Copy)]
pub(super) struct Theme {
    pub canvas: u32,
    pub sidebar: u32,
    pub surface: u32,
    pub hover: u32,
    pub line: u32,
    pub text: u32,
    pub secondary: u32,
    pub accent: u32,
    pub on_accent: u32,
    pub bubble: u32,
    pub selection: u32,
    pub online: u32,
    pub warning: u32,
    pub on_warning: u32,
    pub danger: u32,
    pub on_danger: u32,
    shadow: u32,
}

impl Theme {
    /// Light scheme palette mapped onto the semantic tokens.
    fn light() -> Self {
        Self {
            canvas: 0xfbfcff,
            sidebar: 0xeff1f8,
            surface: 0xffffff,
            hover: 0xe1e5f1,
            line: 0xdfe2ef,
            text: 0x222537,
            secondary: 0x60677c,
            accent: 0x5454c6,
            on_accent: 0xffffff,
            bubble: 0xebedfc,
            selection: 0xccd2ff,
            online: 0x22755d,
            warning: 0xfff3df,
            on_warning: 0x78410f,
            danger: 0xffebef,
            on_danger: 0xa52943,
            shadow: 0x202b5310,
        }
    }

    /// Dark scheme palette mapped onto the semantic tokens.
    fn dark() -> Self {
        Self {
            canvas: 0x141620,
            sidebar: 0x1c1f2d,
            surface: 0x272b3b,
            hover: 0x393d50,
            line: 0x34394c,
            text: 0xf1f3ff,
            secondary: 0xb1b7cd,
            accent: 0xafb2ff,
            on_accent: 0x1c1b43,
            bubble: 0x303455,
            selection: 0x464e8b,
            online: 0x73d8b2,
            warning: 0x423323,
            on_warning: 0xffcf8d,
            danger: 0x482932,
            on_danger: 0xffafbb,
            shadow: 0x02030b33,
        }
    }

    pub fn for_window(window: &Window) -> Self {
        match window.appearance() {
            WindowAppearance::Light | WindowAppearance::VibrantLight => Self::light(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self::dark(),
        }
    }

    /// Resolve the active scheme from the configured preference. `System`
    /// defers to the window appearance; `Light`/`Dark` force the scheme.
    pub fn for_preference(window: &Window, preference: ThemePreference) -> Self {
        match preference {
            ThemePreference::Light => Self::light(),
            ThemePreference::Dark => Self::dark(),
            ThemePreference::System => Self::for_window(window),
        }
    }

    pub fn elevation(self, blur: f32) -> Vec<BoxShadow> {
        vec![
            BoxShadow::new(px(0.), px(1.), rgba(self.shadow).into()).blur_radius(px(2.)),
            BoxShadow::new(px(0.), px(blur / 4.), rgba(self.shadow).into()).blur_radius(px(blur)),
        ]
    }
}

pub(super) fn app_icon(size: f32) -> impl IntoElement {
    static ICON: LazyLock<Arc<Image>> = LazyLock::new(|| {
        Arc::new(Image::from_bytes(
            ImageFormat::Png,
            include_bytes!("icons/128x128.png").to_vec(),
        ))
    });
    img(Arc::clone(&ICON)).size(px(size)).flex_none()
}

pub(super) fn mark(size: f32, color: u32) -> impl IntoElement {
    svg()
        .data(include_bytes!("icons/claw-mark-mono.svg"))
        .size(px(size))
        .text_color(rgb(color))
        .flex_none()
}

// One 24-unit grid and rounded terminals keep different optical sizes aligned.
#[derive(Clone, Copy)]
pub(super) enum Icon {
    Sidebar,
    Back,
    Compose,
    Search,
    Enter,
    Chat,
    Pin,
    Unpin,
    Clip,
    File,
    Close,
    Send,
    Model,
    Tool,
    Info,
    Sync,
    Quote,
    Note,
    Trash,
    Check,
    Tune,
    Agents,
}

impl Icon {
    pub fn draw(self, size: f32, color: u32) -> impl IntoElement {
        let path = match self {
            Self::Sidebar => {
                "M6.5 4h11A3.5 3.5 0 0 1 21 7.5v9a3.5 3.5 0 0 1-3.5 3.5h-11A3.5 3.5 0 0 1 3 16.5v-9A3.5 3.5 0 0 1 6.5 4ZM9 4v16M5.8 8h.5m-.5 3h.5"
            }
            Self::Back => "M14.75 4.5 7.25 12l7.5 7.5",
            Self::Compose => {
                "M12 4.5H8c-3 0-4.5 1.5-4.5 4.5v7c0 3 1.5 4.5 4.5 4.5h7c3 0 4.5-1.5 4.5-4.5v-4M10 11.6l8.2-8.2a1.85 1.85 0 0 1 2.6 2.6L12.6 14.2 9 15.2Z"
            }
            Self::Search => "M17.5 10.5a7 7 0 1 1-14 0 7 7 0 1 1 14 0ZM16 16l5 5",
            Self::Enter => "M20 5v7a3 3 0 0 1-3 3H4m5-5-5 5 5 5",
            Self::Chat => {
                "M7.5 4h9A4.5 4.5 0 0 1 21 8.5v5a4.5 4.5 0 0 1-4.5 4.5H11L5.5 21v-3.5A4.5 4.5 0 0 1 3 13.5v-5A4.5 4.5 0 0 1 7.5 4ZM8 9.5h8M8 13h5"
            }
            Self::Pin => {
                "m9.5 5 9.5 9.5m-8-8-5.5 5 7 7 5-5.5M4 10l10 10M15 3l6 6m-4.5-4.5-5 2m8 1-2 5M9 15l-6 6"
            }
            Self::Unpin => {
                "M3 3l18 18M14 3l7 7m-5.5-5.5L12 7m7.5 1.5-3 4.5M7 10l-3 1 9 9 1-3M8.5 15.5 3 21"
            }
            Self::Clip => {
                "M19.5 11.4 11.8 19a5.5 5.5 0 0 1-7.8-7.8l8.1-8a3.8 3.8 0 0 1 5.4 5.4l-8.1 8a2 2 0 0 1-2.8-2.8l7-7"
            }
            Self::File => {
                "M13 3H7.5A2.5 2.5 0 0 0 5 5.5v13A2.5 2.5 0 0 0 7.5 21h9a2.5 2.5 0 0 0 2.5-2.5V9Zm0 0v4.5A1.5 1.5 0 0 0 14.5 9H19M9 13h6m-6 3.5h4"
            }
            Self::Close => "M6.5 6.5l11 11m0-11-11 11",
            Self::Send => "M12 20V4.5M5.5 11 12 4.5l6.5 6.5",
            Self::Model => {
                "m4 7 7-4a2 2 0 0 1 2 0l7 4v10l-7 4a2 2 0 0 1-2 0l-7-4ZM4 7l8 4.5L20 7m-8 4.5V21"
            }
            Self::Tool => "m8.5 6-6 6 6 6m7-12 6 6-6 6M14 4l-4 16",
            Self::Info => "M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0ZM12 11v5m0-9v.5",
            Self::Sync => {
                "M4 9a8.5 8.5 0 0 1 14-3l2 2M20 3v5h-5m5 7a8.5 8.5 0 0 1-14 3l-2-2m0 5v-5h5"
            }
            Self::Quote => "M4 6h6v7c0 3-2 5-5 6m-1-13v7h6m4-7h6v7c0 3-2 5-5 6m-1-13v7h6",
            Self::Note => {
                "M5 3.5h14a1 1 0 0 1 1 1V15l-5.5 5.5H5a1 1 0 0 1-1-1v-15a1 1 0 0 1 1-1ZM14.5 20V15H20M8 8h8M8 12h4"
            }
            Self::Trash => "M4 6h16M9 6V3.5h6V6M6 6l1 14h10l1-14M10 10v6m4-6v6",
            Self::Check => "M5 12.5 10 17l9-10",
            Self::Tune => "M4 7h8m5 0h3M4 12h3m5 0h10M4 17h10m4 0h2M15 5v4m-5 1v4m7 1v4",
            Self::Agents => {
                "M15.5 19v-1.4a3.6 3.6 0 0 0-3.6-3.6H8.1a3.6 3.6 0 0 0-3.6 3.6V19M10 10.8a3.5 3.5 0 1 0 0-7 3.5 3.5 0 0 0 0 7ZM19.5 19v-1.4a3.6 3.6 0 0 0-2.7-3.5M15 3.9a3.5 3.5 0 0 1 0 6.7"
            }
        };
        let data = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="{path}"/></svg>"#
        );
        svg()
            .data(data.as_bytes())
            .size(px(size))
            .flex_none()
            .text_color(rgb(color))
    }
}

pub(super) struct Hint(pub SharedString);

impl Render for Hint {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::for_window(window);
        div()
            .max_w((window.viewport_size().width - px(24.)).min(px(360.)))
            .p_2()
            .rounded(px(9.))
            .shadow(theme.elevation(10.))
            .bg(rgb(theme.text))
            .text_color(rgb(theme.canvas))
            .text_size(px(13.))
            .child(self.0.clone())
    }
}

pub(super) fn icon_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    icon: Icon,
    theme: Theme,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    div()
        .id(id)
        .tab_index(0)
        .role(gpui::Role::Button)
        .aria_label(label.clone())
        .tooltip(move |_, cx: &mut App| cx.new(|_| Hint(label.clone())).into())
        .size(px(TARGET))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .cursor_pointer()
        .border_2()
        .border_color(gpui::transparent_black())
        .hover(|style| style.bg(rgb(theme.hover)))
        .active(|style| style.bg(rgb(theme.selection)))
        .focus(|style| style.border_color(rgb(theme.accent)))
        .child(icon.draw(20., theme.text))
}
