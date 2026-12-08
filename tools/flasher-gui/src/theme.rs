use iced::border::Radius;
use iced::font::{self, Font};
use iced::theme::Palette;
use iced::widget::{button, checkbox, container, overlay::menu, pick_list, progress_bar, scrollable, text_input};
use iced::{Background, Border, Color, Shadow, Theme, Vector, color};

pub const UI_FONT_FAMILY: font::Family = font::Family::Name("Inter");
pub const MONO_FONT_FAMILY: font::Family = font::Family::Name("JetBrains Mono");

pub const FONT_REGULAR: Font = Font {
    family: UI_FONT_FAMILY,
    weight: font::Weight::Normal,
    ..Font::DEFAULT
};

pub const FONT_MEDIUM: Font = Font {
    family: UI_FONT_FAMILY,
    weight: font::Weight::Medium,
    ..Font::DEFAULT
};

pub const FONT_SEMIBOLD: Font = Font {
    family: UI_FONT_FAMILY,
    weight: font::Weight::Semibold,
    ..Font::DEFAULT
};

pub const FONT_BOLD: Font = Font {
    family: UI_FONT_FAMILY,
    weight: font::Weight::Bold,
    ..Font::DEFAULT
};

pub const FONT_MONO: Font = Font {
    family: MONO_FONT_FAMILY,
    weight: font::Weight::Normal,
    ..Font::DEFAULT
};

pub const FONT_MONO_BOLD: Font = Font {
    family: MONO_FONT_FAMILY,
    weight: font::Weight::Bold,
    ..Font::DEFAULT
};

// Midnight Graphite & Electric Cobalt Studio Palette
pub const BG_SIDEBAR: Color = color!(0x080C12);
pub const BG_CANVAS: Color = color!(0x0D121B);
pub const BG_CARD: Color = color!(0x131A26);
pub const BG_CARD_ALT: Color = color!(0x172030);
pub const BG_RECESSED: Color = color!(0x0B1018);
pub const BG_CONSOLE: Color = color!(0x070A0F);
pub const BG_DOCK: Color = color!(0x101621);

pub const BORDER_HAIRLINE: Color = color!(0x1F2A3B);
pub const BORDER_INPUT: Color = color!(0x2A384E);
pub const BORDER_FOCUS: Color = color!(0x4C8DF6);

pub const COBALT: Color = color!(0x3B82F6);
pub const COBALT_HOVER: Color = color!(0x2563EB);
pub const COBALT_PRESSED: Color = color!(0x1D4ED8);
pub const COBALT_TINT: Color = color!(0x162947);
pub const COBALT_GLOW_TEXT: Color = color!(0x93C5FD);

pub const EMERALD_BG: Color = color!(0x0E2922);
pub const EMERALD_BORDER: Color = color!(0x1F5D4A);
pub const EMERALD_TEXT: Color = color!(0x34D399);

pub const AMBER_BG: Color = color!(0x2B2110);
pub const AMBER_BORDER: Color = color!(0x5E4518);
pub const AMBER_TEXT: Color = color!(0xFBBF24);

pub const ROSE_BG: Color = color!(0x2D141C);
pub const ROSE_BORDER: Color = color!(0x5E2434);
pub const ROSE_TEXT: Color = color!(0xFB7185);

pub const TEXT_HEADING: Color = color!(0xF1F5F9);
pub const TEXT_PRIMARY: Color = color!(0xCBD5E1);
pub const TEXT_MUTED: Color = color!(0x8B9BB4);
pub const TEXT_DIM: Color = color!(0x64748B);

pub fn studio_theme() -> Theme {
    Theme::custom(
        String::from("Studio Slate"),
        Palette {
            background: BG_CANVAS,
            text: TEXT_PRIMARY,
            primary: COBALT,
            success: EMERALD_TEXT,
            warning: AMBER_TEXT,
            danger: ROSE_TEXT,
        },
    )
}

pub fn sidebar_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_SIDEBAR)),
        border: Border {
            color: BORDER_HAIRLINE,
            width: 1.0,
            radius: Radius::from(0.0),
        },
        ..Default::default()
    }
}

pub fn card_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_CARD)),
        border: Border {
            color: BORDER_HAIRLINE,
            width: 1.0,
            radius: Radius::from(12.0),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.25),
            offset: Vector::new(0.0, 4.0),
            blur_radius: 12.0,
        },
        ..Default::default()
    }
}

pub fn dock_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_DOCK)),
        border: Border {
            color: BORDER_HAIRLINE,
            width: 1.0,
            radius: Radius::from(12.0),
        },
        ..Default::default()
    }
}

pub fn recessed_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_RECESSED)),
        border: Border {
            color: BORDER_HAIRLINE,
            width: 1.0,
            radius: Radius::from(9.0),
        },
        ..Default::default()
    }
}

pub fn console_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_CONSOLE)),
        border: Border {
            color: BORDER_HAIRLINE,
            width: 1.0,
            radius: Radius::from(10.0),
        },
        ..Default::default()
    }
}

pub fn pill_badge_style(bg: Color, border_col: Color, txt: Color, radius: f32) -> container::Style {
    container::Style {
        background: Some(Background::Color(bg)),
        text_color: Some(txt),
        border: Border {
            color: border_col,
            width: 1.0,
            radius: Radius::from(radius),
        },
        ..Default::default()
    }
}

pub fn modal_backdrop_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(Color::from_rgba(0.02, 0.03, 0.06, 0.78))),
        ..Default::default()
    }
}

pub fn modal_card_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_CARD_ALT)),
        border: Border {
            color: BORDER_INPUT,
            width: 1.0,
            radius: Radius::from(14.0),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.55),
            offset: Vector::new(0.0, 12.0),
            blur_radius: 28.0,
        },
        ..Default::default()
    }
}

pub fn nav_button_style(active: bool, accent: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let bg = if active {
            COBALT_TINT
        } else if accent {
            Color::from_rgb8(0x16, 0x2F, 0x28)
        } else if hovered {
            color!(0x121A26)
        } else {
            Color::TRANSPARENT
        };
        let border_color = if active {
            Color::from_rgba(0.23, 0.51, 0.96, 0.45)
        } else if accent {
            EMERALD_BORDER
        } else {
            Color::TRANSPARENT
        };
        let text_color = if active {
            TEXT_HEADING
        } else if accent {
            EMERALD_TEXT
        } else if hovered {
            TEXT_HEADING
        } else {
            TEXT_MUTED
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color,
            border: Border {
                color: border_color,
                width: 1.0,
                radius: Radius::from(8.0),
            },
            ..Default::default()
        }
    }
}

pub fn primary_button_style(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, txt, brd) = match status {
        button::Status::Disabled => (color!(0x1C283B), TEXT_DIM, color!(0x243247)),
        button::Status::Pressed => (COBALT_PRESSED, Color::WHITE, COBALT),
        button::Status::Hovered => (COBALT_HOVER, Color::WHITE, color!(0x60A5FA)),
        button::Status::Active => (COBALT, Color::WHITE, color!(0x3B82F6)),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: txt,
        border: Border {
            color: brd,
            width: 1.0,
            radius: Radius::from(8.0),
        },
        ..Default::default()
    }
}

pub fn secondary_button_style(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, txt, brd) = match status {
        button::Status::Disabled => (color!(0x101620), TEXT_DIM, color!(0x1B2331)),
        button::Status::Pressed => (color!(0x1A2435), TEXT_HEADING, BORDER_FOCUS),
        button::Status::Hovered => (color!(0x1E293B), TEXT_HEADING, color!(0x3B4D6B)),
        button::Status::Active => (BG_CARD_ALT, TEXT_PRIMARY, BORDER_INPUT),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: txt,
        border: Border {
            color: brd,
            width: 1.0,
            radius: Radius::from(8.0),
        },
        ..Default::default()
    }
}

pub fn quiet_button_style(danger: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme, status| {
        let (bg, txt, brd) = match status {
            button::Status::Disabled => (Color::TRANSPARENT, TEXT_DIM, Color::TRANSPARENT),
            button::Status::Hovered | button::Status::Pressed => {
                if danger {
                    (ROSE_BG, ROSE_TEXT, ROSE_BORDER)
                } else {
                    (COBALT_TINT, COBALT_GLOW_TEXT, Color::TRANSPARENT)
                }
            }
            button::Status::Active => (
                Color::TRANSPARENT,
                if danger { ROSE_TEXT } else { TEXT_MUTED },
                Color::TRANSPARENT,
            ),
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: txt,
            border: Border {
                color: brd,
                width: 1.0,
                radius: Radius::from(7.0),
            },
            ..Default::default()
        }
    }
}

pub fn pill_button_style(selected: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme, status| {
        let (bg, txt, brd) = match status {
            button::Status::Disabled => (color!(0x0E141E), TEXT_DIM, color!(0x1B2433)),
            _ if selected => (COBALT_TINT, COBALT_GLOW_TEXT, COBALT),
            button::Status::Hovered | button::Status::Pressed => {
                (color!(0x1B2638), TEXT_HEADING, color!(0x364966))
            }
            button::Status::Active => (color!(0x121925), TEXT_MUTED, BORDER_HAIRLINE),
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: txt,
            border: Border {
                color: brd,
                width: 1.0,
                radius: Radius::from(7.0),
            },
            ..Default::default()
        }
    }
}

pub fn history_row_button_style(odd: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let bg = if hovered {
            COBALT_TINT
        } else if odd {
            color!(0x111722)
        } else {
            BG_CARD
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: if hovered { TEXT_HEADING } else { TEXT_PRIMARY },
            border: Border {
                color: if hovered { COBALT } else { BORDER_HAIRLINE },
                width: 1.0,
                radius: Radius::from(8.0),
            },
            ..Default::default()
        }
    }
}

pub fn input_style(error: bool) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
    move |_theme, status| {
        let border_color = if error {
            ROSE_TEXT
        } else {
            match status {
                text_input::Status::Focused { .. } => BORDER_FOCUS,
                text_input::Status::Hovered => color!(0x3D5070),
                text_input::Status::Disabled => BORDER_HAIRLINE,
                text_input::Status::Active => BORDER_INPUT,
            }
        };
        let bg = if matches!(status, text_input::Status::Disabled) {
            color!(0x0C1119)
        } else {
            BG_RECESSED
        };
        text_input::Style {
            background: Background::Color(bg),
            border: Border {
                color: border_color,
                width: 1.0,
                radius: Radius::from(8.0),
            },
            icon: TEXT_DIM,
            placeholder: TEXT_DIM,
            value: if matches!(status, text_input::Status::Disabled) {
                TEXT_DIM
            } else {
                TEXT_HEADING
            },
            selection: COBALT_TINT,
        }
    }
}

pub fn pick_list_style(_theme: &Theme, status: pick_list::Status) -> pick_list::Style {
    let border_color = match status {
        pick_list::Status::Opened { .. } => BORDER_FOCUS,
        pick_list::Status::Hovered => color!(0x3D5070),
        pick_list::Status::Active => BORDER_INPUT,
    };
    pick_list::Style {
        text_color: TEXT_HEADING,
        placeholder_color: TEXT_DIM,
        handle_color: TEXT_MUTED,
        background: Background::Color(BG_RECESSED),
        border: Border {
            color: border_color,
            width: 1.0,
            radius: Radius::from(8.0),
        },
    }
}

pub fn pick_list_menu_style(_theme: &Theme) -> menu::Style {
    menu::Style {
        background: Background::Color(BG_CARD_ALT),
        border: Border {
            color: BORDER_INPUT,
            width: 1.0,
            radius: Radius::from(9.0),
        },
        text_color: TEXT_PRIMARY,
        selected_text_color: TEXT_HEADING,
        selected_background: Background::Color(COBALT_TINT),
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.45),
            offset: Vector::new(0.0, 6.0),
            blur_radius: 16.0,
        },
    }
}

pub fn progress_style(_theme: &Theme) -> progress_bar::Style {
    progress_bar::Style {
        background: Background::Color(color!(0x192334)),
        bar: Background::Color(COBALT),
        border: Border {
            color: BORDER_HAIRLINE,
            width: 0.0,
            radius: Radius::from(4.0),
        },
    }
}

pub fn checkbox_style(_theme: &Theme, status: checkbox::Status) -> checkbox::Style {
    let (checked, hovered, disabled) = match status {
        checkbox::Status::Active { is_checked } => (is_checked, false, false),
        checkbox::Status::Hovered { is_checked } => (is_checked, true, false),
        checkbox::Status::Disabled { is_checked } => (is_checked, false, true),
    };
    checkbox::Style {
        background: Background::Color(if checked {
            if disabled { color!(0x1F3B6E) } else { COBALT }
        } else {
            BG_RECESSED
        }),
        icon_color: Color::WHITE,
        border: Border {
            color: if checked {
                COBALT
            } else if hovered {
                BORDER_FOCUS
            } else {
                BORDER_INPUT
            },
            width: 1.0,
            radius: Radius::from(5.0),
        },
        text_color: Some(if disabled { TEXT_DIM } else { TEXT_PRIMARY }),
    }
}

pub fn scrollable_style(theme: &Theme, status: scrollable::Status) -> scrollable::Style {
    let mut base = scrollable::default(theme, status);
    base.container.background = None;
    base.vertical_rail.scroller.background = Background::Color(color!(0x2B394F));
    base.horizontal_rail.scroller.background = Background::Color(color!(0x2B394F));
    base
}
