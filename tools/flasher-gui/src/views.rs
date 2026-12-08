use std::f32::consts::TAU;

use flasher_worker::layout::coloros;
use iced::widget::{
    button, checkbox, column, container, markdown, pick_list, progress_bar, row, rule, scrollable,
    space, stack, text, text_input,
};
use iced::{Alignment, Center, Color, Element, Fill, FillPortion, Left};

use crate::docs::DocKind;
use crate::icons;
use crate::state::{
    APP_VERSION, AppState, Message, ModalState, Page, STEP_LABELS, current_backend_label,
    region_display,
};
use crate::theme;

fn page_header(page: Page) -> (&'static str, &'static str) {
    match page {
        Page::Setup => (
            "New package",
            "Turn a full OTA into a verified flasher archive or ready-to-flash folder.",
        ),
        Page::History => ("Build history", "Finished builds stored in your output folder."),
        Page::Environment => (
            "Environment",
            "Native runtime telemetry, bundled tools, self-tests, and updates.",
        ),
        Page::Output => (
            "Build output",
            "Live task streaming, five-stage progress, and log export.",
        ),
        Page::Docs => (
            "Documentation",
            "Built-in manual, bloat storage architecture, and third-party notices.",
        ),
    }
}

fn section_badge<'a>(num: &'a str) -> Element<'a, Message> {
    container(
        text(num)
            .size(12)
            .line_height(1.0)
            .font(theme::FONT_MONO_BOLD)
            .align_x(Center)
            .align_y(Center),
    )
    .padding([5, 9])
    .align_x(Center)
    .align_y(Center)
    .style(|_| {
        theme::pill_badge_style(
            theme::COBALT_TINT,
            Color::from_rgba(0.23, 0.51, 0.96, 0.45),
            theme::COBALT_GLOW_TEXT,
            6.0,
        )
    })
    .into()
}

fn field_label<'a>(label: &'a str) -> Element<'a, Message> {
    text(label)
        .size(12)
        .font(theme::FONT_BOLD)
        .color(theme::TEXT_MUTED)
        .into()
}

fn action_button<'a>(
    label: &'a str,
    icon_handle: Option<&'static iced::widget::svg::Handle>,
    enabled: bool,
    on_press: Message,
) -> Element<'a, Message> {
    let icon_color = if enabled {
        theme::TEXT_PRIMARY
    } else {
        theme::TEXT_DIM
    };
    let mut content = row![].spacing(7).align_y(Center);
    if let Some(h) = icon_handle {
        content = content.push(icons::render(h, 15.0, icon_color));
    }
    if !label.is_empty() {
        content = content.push(
            text(label)
                .size(13)
                .line_height(1.05)
                .font(theme::FONT_SEMIBOLD)
                .align_y(Center),
        );
    }
    let btn = button(content)
        .padding([9, 14])
        .style(theme::secondary_button_style);
    if enabled {
        btn.on_press(on_press).into()
    } else {
        btn.into()
    }
}

fn primary_button<'a>(
    label: &'a str,
    icon_handle: Option<&'static iced::widget::svg::Handle>,
    enabled: bool,
    on_press: Message,
) -> Element<'a, Message> {
    let icon_color = if enabled {
        Color::WHITE
    } else {
        theme::TEXT_DIM
    };
    let mut content = row![].spacing(8).align_y(Center);
    if let Some(h) = icon_handle {
        content = content.push(icons::render(h, 15.0, icon_color));
    }
    content = content.push(
        text(label)
            .size(14)
            .line_height(1.05)
            .font(theme::FONT_BOLD)
            .align_y(Center),
    );
    let btn = button(content)
        .padding([10, 20])
        .style(theme::primary_button_style);
    if enabled {
        btn.on_press(on_press).into()
    } else {
        btn.into()
    }
}

fn quiet_button<'a>(
    label: &'a str,
    icon_handle: &'static iced::widget::svg::Handle,
    danger: bool,
    spinning_rad: Option<f32>,
    enabled: bool,
    on_press: Message,
) -> Element<'a, Message> {
    let icon_color = if !enabled {
        theme::TEXT_DIM
    } else if spinning_rad.is_some() {
        theme::COBALT_GLOW_TEXT
    } else if danger {
        theme::ROSE_TEXT
    } else {
        theme::TEXT_MUTED
    };
    let icon = match spinning_rad {
        Some(rad) => icons::render_rotated(icon_handle, 15.0, icon_color, rad),
        None => icons::render(icon_handle, 15.0, icon_color),
    };
    let btn = button(
        row![
            icon,
            text(label)
                .size(13)
                .line_height(1.05)
                .font(theme::FONT_SEMIBOLD)
                .align_y(Center)
        ]
        .spacing(6)
        .align_y(Center),
    )
    .padding([6, 10])
    .style(theme::quiet_button_style(danger));
    if enabled {
        btn.on_press(on_press).into()
    } else {
        btn.into()
    }
}

fn pill_button<'a>(
    label: &'a str,
    selected: bool,
    enabled: bool,
    on_press: Message,
) -> Element<'a, Message> {
    let btn = button(
        text(label)
            .size(13)
            .line_height(1.05)
            .font(if selected {
                theme::FONT_BOLD
            } else {
                theme::FONT_SEMIBOLD
            })
            .align_x(Center)
            .align_y(Center),
    )
    .padding([7, 14])
    .style(theme::pill_button_style(selected));
    if enabled {
        btn.on_press(on_press).into()
    } else {
        btn.into()
    }
}

fn nav_button<'a>(
    label: impl Into<String>,
    icon_handle: &'static iced::widget::svg::Handle,
    active: bool,
    accent: bool,
    on_press: Message,
) -> Element<'a, Message> {
    let icon_color = if accent {
        theme::EMERALD_TEXT
    } else if active {
        theme::COBALT_GLOW_TEXT
    } else {
        theme::TEXT_MUTED
    };
    button(
        row![
            icons::render(icon_handle, 16.0, icon_color),
            text(label.into())
                .size(14)
                .line_height(1.05)
                .font(if active || accent {
                    theme::FONT_BOLD
                } else {
                    theme::FONT_SEMIBOLD
                })
                .align_y(Center),
        ]
        .spacing(11)
        .align_y(Center),
    )
    .width(Fill)
    .padding([10, 13])
    .style(theme::nav_button_style(active, accent))
    .on_press(on_press)
    .into()
}

pub fn view(state: &AppState) -> Element<'_, Message> {
    let sidebar = view_sidebar(state);
    let main_area = view_main_area(state);
    let shell: Element<'_, Message> = row![sidebar, main_area].width(Fill).height(Fill).into();

    if let Some(modal) = &state.modal {
        stack![shell, view_modal(modal)].width(Fill).height(Fill).into()
    } else {
        shell
    }
}

fn view_sidebar(state: &AppState) -> Element<'_, Message> {
    let brand_icon = container(icons::render(&icons::LAYERS, 22.0, theme::COBALT_GLOW_TEXT))
        .width(38)
        .height(38)
        .align_x(Center)
        .align_y(Center)
        .style(|_| {
            theme::pill_badge_style(
                theme::COBALT_TINT,
                Color::from_rgba(0.23, 0.51, 0.96, 0.45),
                theme::COBALT_GLOW_TEXT,
                10.0,
            )
        });

    let brand = row![
        brand_icon,
        column![
            text("Flasher")
                .size(22)
                .font(theme::FONT_BOLD)
                .color(theme::TEXT_HEADING),
            text("BUILDER STUDIO")
                .size(11)
                .font(theme::FONT_BOLD)
                .color(theme::COBALT_GLOW_TEXT),
        ]
        .spacing(2),
    ]
    .spacing(11)
    .align_y(Center);

    let mut nav_col = column![
        brand,
        space().height(20),
        text("WORKSPACE")
            .size(11)
            .font(theme::FONT_BOLD)
            .color(theme::TEXT_DIM),
        space().height(4),
        nav_button(
            "New package",
            &icons::BUILD,
            state.active_page == Page::Setup,
            false,
            Message::Navigate(Page::Setup),
        ),
        nav_button(
            "Build history",
            &icons::CLOCK,
            state.active_page == Page::History,
            false,
            Message::Navigate(Page::History),
        ),
        nav_button(
            "Environment",
            &icons::SETTINGS,
            state.active_page == Page::Environment,
            false,
            Message::Navigate(Page::Environment),
        ),
    ]
    .spacing(6);

    if state.output_available {
        nav_col = nav_col.push(nav_button(
            "Build output",
            &icons::TERMINAL,
            state.active_page == Page::Output,
            false,
            Message::Navigate(Page::Output),
        ));
    }

    nav_col = nav_col.push(space().height(Fill));

    if let Some(info) = &state.update_info {
        nav_col = nav_col.push(nav_button(
            format!("Update {}", info.version),
            &icons::DOWNLOAD,
            false,
            true,
            Message::OpenUpdateRelease,
        ));
    }

    nav_col = nav_col.push(nav_button(
        "Documentation",
        &icons::HELP,
        state.active_page == Page::Docs,
        false,
        Message::OpenDocs,
    ));

    let engine_chip = container(
        row![
            text(format!("v{APP_VERSION}"))
                .size(11)
                .line_height(1.0)
                .font(theme::FONT_MONO)
                .color(theme::TEXT_MUTED)
                .align_y(Center),
            space().width(Fill),
            text(if cfg!(windows) { "DX12" } else { "Vulkan" })
                .size(11)
                .line_height(1.0)
                .font(theme::FONT_MONO_BOLD)
                .color(theme::COBALT_GLOW_TEXT)
                .align_y(Center),
        ]
        .align_y(Center),
    )
    .padding([8, 11])
    .align_y(Center)
    .style(theme::recessed_style);

    nav_col = nav_col.push(space().height(6)).push(engine_chip);

    container(nav_col)
        .width(232)
        .height(Fill)
        .padding([24, 16])
        .style(theme::sidebar_style)
        .into()
}

fn view_main_area(state: &AppState) -> Element<'_, Message> {
    let (title, subtitle) = page_header(state.active_page);
    let is_cos = coloros(state.device_code(), &state.region);
    let os_pill = container(
        text(if is_cos { "COLOROS" } else { "OXYGENOS" })
            .size(12)
            .line_height(1.0)
            .font(theme::FONT_MONO_BOLD)
            .align_x(Center)
            .align_y(Center),
    )
    .padding([6, 12])
    .align_x(Center)
    .align_y(Center)
    .style(move |_| {
        if is_cos {
            theme::pill_badge_style(theme::AMBER_BG, theme::AMBER_BORDER, theme::AMBER_TEXT, 99.0)
        } else {
            theme::pill_badge_style(
                theme::COBALT_TINT,
                Color::from_rgba(0.23, 0.51, 0.96, 0.45),
                theme::COBALT_GLOW_TEXT,
                99.0,
            )
        }
    });

    let header = row![
        column![
            text(title)
                .size(28)
                .font(theme::FONT_BOLD)
                .color(theme::TEXT_HEADING),
            text(subtitle).size(14).color(theme::TEXT_MUTED),
        ]
        .spacing(4),
        space().width(Fill),
        os_pill,
    ]
    .align_y(Center);

    let body: Element<'_, Message> = match state.active_page {
        Page::Setup => view_setup_page(state),
        Page::History => view_history_page(state),
        Page::Environment => view_env_page(state),
        Page::Output => view_output_page(state),
        Page::Docs => view_docs_page(state),
    };

    let footer = row![
        text("CONFIGURE  ·  BLOAT FILES  ·  OTA SOURCE  ·  PACKAGE")
            .size(11)
            .font(theme::FONT_MONO)
            .color(theme::TEXT_DIM),
        space().width(Fill),
        text(current_backend_label())
            .size(11)
            .color(theme::TEXT_DIM),
    ]
    .align_y(Center);

    container(
        column![header, body, footer]
            .spacing(14)
            .width(Fill)
            .height(Fill),
    )
    .width(Fill)
    .height(Fill)
    .padding([22, 28])
    .into()
}

fn view_setup_page(state: &AppState) -> Element<'_, Message> {
    let busy = state.is_busy();
    let unlocked = !busy && !state.dialog_open;

    // 01 Package configuration
    let dev_picker = pick_list(
        state.devices.as_slice(),
        Some(&state.device),
        Message::SelectDevice,
    )
    .width(Fill)
    .padding([9, 12])
    .text_size(14)
    .font(theme::FONT_MEDIUM)
    .style(theme::pick_list_style)
    .menu_style(theme::pick_list_menu_style);

    let kind_picker = pick_list(
        state.kinds.as_slice(),
        Some(&state.kind),
        Message::SelectKind,
    )
    .width(Fill)
    .padding([9, 12])
    .text_size(14)
    .font(theme::FONT_MEDIUM)
    .style(theme::pick_list_style)
    .menu_style(theme::pick_list_menu_style);

    let region_controls: Element<'_, Message> = if state.use_region_combo {
        pick_list(
            state.regions.as_slice(),
            Some(&state.region),
            Message::SelectRegion,
        )
        .width(Fill)
        .padding([9, 12])
        .text_size(14)
        .font(theme::FONT_MEDIUM)
        .style(theme::pick_list_style)
        .menu_style(theme::pick_list_menu_style)
        .into()
    } else {
        let mut r_row = row![].spacing(7);
        for code in ["GLO", "EU", "IN", "NA", "CN"] {
            if state.regions.iter().any(|r| r == code) {
                let label = if code == "GLO" { "Global" } else { code };
                r_row = r_row.push(pill_button(
                    label,
                    state.region == code,
                    unlocked,
                    Message::SelectRegion(code.to_string()),
                ));
            }
        }
        r_row.into()
    };

    let card_01 = container(
        column![
            row![
                section_badge("01"),
                text("Package configuration")
                    .size(17)
                    .font(theme::FONT_BOLD)
                    .color(theme::TEXT_HEADING),
                space().width(Fill),
            ]
            .spacing(9)
            .align_y(Center),
            row![
                column![field_label("DEVICE"), dev_picker]
                    .spacing(5)
                    .width(FillPortion(1)),
                column![field_label("FLASHER TYPE"), kind_picker]
                    .spacing(5)
                    .width(FillPortion(1)),
            ]
            .spacing(12),
            column![field_label("REGION"), region_controls].spacing(6),
            text(format!(
                "{}  ·  {} ({})  ·  Template: {}",
                state.kind,
                region_display(&state.region),
                state.region,
                state.script_info()
            ))
            .width(Fill)
            .size(12)
            .color(theme::TEXT_DIM),
        ]
        .spacing(11),
    )
    .width(FillPortion(1))
    .padding([15, 18])
    .style(theme::card_style);

    // 02 Bloat files
    let spin_rad = if state.bloat_scanning {
        Some(state.anim_phase * TAU)
    } else {
        None
    };
    let status_pill = container(
        text(&state.bloat_status_text)
            .size(12)
            .line_height(1.0)
            .font(theme::FONT_BOLD)
            .align_x(Center)
            .align_y(Center),
    )
    .padding([5, 11])
    .align_x(Center)
    .align_y(Center)
    .style(
        move |_| match state.bloat_status_tone {
            1 => theme::pill_badge_style(theme::EMERALD_BG, theme::EMERALD_BORDER, theme::EMERALD_TEXT, 99.0),
            2 => theme::pill_badge_style(theme::ROSE_BG, theme::ROSE_BORDER, theme::ROSE_TEXT, 99.0),
            _ => theme::pill_badge_style(
                theme::COBALT_TINT,
                Color::from_rgba(0.23, 0.51, 0.96, 0.4),
                theme::COBALT_GLOW_TEXT,
                99.0,
            ),
        },
    );

    let bloat_path_input = text_input("Bloat folder", &state.bloat_dir)
        .width(Fill)
        .padding([9, 12])
        .size(13)
        .style(theme::input_style(false));

    let dl_label = if state.bloat_required && state.bloat_ready {
        "Re-download bloat"
    } else {
        "Download bloat"
    };

    let card_02 = container(
        column![
            row![
                section_badge("02"),
                text("Bloat files")
                    .size(17)
                    .font(theme::FONT_BOLD)
                    .color(theme::TEXT_HEADING),
                space().width(Fill),
                quiet_button(
                    "Open",
                    &icons::FOLDER,
                    false,
                    None,
                    unlocked,
                    Message::OpenBloatFolder,
                ),
                quiet_button(
                    "Recheck",
                    &icons::REFRESH,
                    false,
                    spin_rad,
                    unlocked && state.bloat_required && !state.bloat_scanning,
                    Message::RecheckBloat,
                ),
            ]
            .spacing(6)
            .align_y(Center),
            row![
                status_pill,
                text(&state.bloat_info_text)
                    .width(Fill)
                    .size(13)
                    .color(theme::TEXT_MUTED),
            ]
            .spacing(10)
            .align_y(Center),
            row![
                bloat_path_input,
                action_button(
                    "Choose folder",
                    Some(&icons::FOLDER),
                    unlocked,
                    Message::ChooseBloatFolder,
                ),
            ]
            .spacing(8)
            .align_y(Center),
            row![
                action_button(
                    dl_label,
                    Some(if state.bloat_required && state.bloat_ready {
                        &icons::CHECK
                    } else {
                        &icons::DOWNLOAD
                    }),
                    unlocked && state.bloat_required,
                    Message::DownloadBloat,
                ),
                space().width(Fill),
                quiet_button(
                    "Delete bloat",
                    &icons::TRASH,
                    true,
                    None,
                    unlocked && state.bloat_required && state.bloat_ready,
                    Message::DeleteBloat,
                ),
            ]
            .align_y(Center),
        ]
        .spacing(10),
    )
    .width(FillPortion(1))
    .padding([15, 18])
    .style(theme::card_style);

    let top_row = row![card_01, card_02].spacing(16);

    // 03 OTA source
    let gate_blocked = state.bloat_required && (state.bloat_scanning || !state.bloat_ready);
    let ota_enabled = unlocked;

    let segmented = container(
        row![
            pill_button(
                "Local file",
                state.source_mode == 0,
                ota_enabled,
                Message::SelectSourceMode(0),
            ),
            pill_button(
                "Download URL",
                state.source_mode == 1,
                ota_enabled,
                Message::SelectSourceMode(1),
            ),
            pill_button(
                "Version catalog",
                state.source_mode == 2,
                ota_enabled,
                Message::SelectSourceMode(2),
            ),
        ]
        .spacing(4),
    )
    .padding(3)
    .style(theme::recessed_style);

    let ota_body: Element<'_, Message> = if state.source_mode != 2 {
        let placeholder = if state.source_mode == 1 {
            "https://…/full-OTA.zip"
        } else {
            "Choose a full OTA .zip archive"
        };
        let mut ota_input = text_input(placeholder, &state.ota_text)
            .width(Fill)
            .padding([9, 12])
            .size(13)
            .style(theme::input_style(false));
        if ota_enabled {
            ota_input = ota_input.on_input(Message::OtaTextChanged);
        }
        let mut ota_row = row![ota_input].spacing(8).align_y(Center);
        if state.source_mode == 0 {
            ota_row = ota_row.push(action_button(
                "Choose ZIP",
                Some(&icons::FOLDER),
                ota_enabled,
                Message::BrowseOta,
            ));
        }
        let primary_col = column![field_label("FULL OTA PACKAGE"), ota_row]
            .spacing(6)
            .width(FillPortion(1));

        if state.requires_base() {
            let mut base_input =
                text_input("Choose Ace 6 CN base OTA or paste URL", &state.base_text)
                    .width(Fill)
                    .padding([9, 12])
                    .size(13)
                    .style(theme::input_style(false));
            if ota_enabled {
                base_input = base_input.on_input(Message::BaseTextChanged);
            }
            let base_col = column![
                field_label("ACE 6 COLOROS BASE OTA"),
                row![
                    base_input,
                    action_button(
                        "Choose ZIP",
                        Some(&icons::FOLDER),
                        ota_enabled,
                        Message::BrowseBase,
                    ),
                ]
                .spacing(8)
                .align_y(Center),
            ]
            .spacing(6)
            .width(FillPortion(1));

            row![primary_col, base_col].spacing(16).into()
        } else {
            primary_col.into()
        }
    } else {
        let ota_picker = pick_list(
            state.ota_choices.as_slice(),
            state.selected_ota_choice(),
            Message::SelectOtaChoice,
        )
        .placeholder("Select OTA version…")
        .width(Fill)
        .padding([9, 12])
        .text_size(14)
        .font(theme::FONT_MEDIUM)
        .style(theme::pick_list_style)
        .menu_style(theme::pick_list_menu_style);

        let ota_detail = state
            .selected_ota_entry()
            .map(|e| state.format_entry_detail(e, true))
            .unwrap_or_else(|| {
                String::from("No version selected. Fetch versions or switch to Local file / URL.")
            });

        let has_ota_sel = state.selected_ota_entry().is_some();
        let target_col = column![
            field_label("TARGET OTA"),
            ota_picker,
            text(ota_detail).size(11).color(theme::TEXT_MUTED),
            row![
                action_button(
                    "Download OTA",
                    Some(&icons::DOWNLOAD),
                    ota_enabled && has_ota_sel,
                    Message::DownloadOta(false),
                ),
                action_button(
                    "Copy download link",
                    Some(&icons::LINK),
                    ota_enabled && has_ota_sel,
                    Message::CopyOtaLink(false),
                ),
            ]
            .spacing(8),
        ]
        .spacing(6)
        .width(FillPortion(1));

        let mut catalog_columns = row![target_col].spacing(16);
        if state.requires_base() {
            let base_picker = pick_list(
                state.base_choices.as_slice(),
                state.selected_base_choice(),
                Message::SelectBaseChoice,
            )
            .placeholder("Select base CN version…")
            .width(Fill)
            .padding([9, 12])
            .text_size(14)
            .font(theme::FONT_MEDIUM)
            .style(theme::pick_list_style)
            .menu_style(theme::pick_list_menu_style);
            let base_detail = state
                .selected_base_entry()
                .map(|e| state.format_entry_detail(e, false))
                .unwrap_or_default();
            let has_base_sel = state.selected_base_entry().is_some();
            catalog_columns = catalog_columns.push(
                column![
                    field_label("ACE 6 COLOROS BASE OTA"),
                    base_picker,
                    text(base_detail).size(11).color(theme::TEXT_MUTED),
                    row![
                        action_button(
                            "Download base OTA",
                            Some(&icons::DOWNLOAD),
                            ota_enabled && has_base_sel,
                            Message::DownloadOta(true),
                        ),
                        action_button(
                            "Copy link",
                            Some(&icons::LINK),
                            ota_enabled && has_base_sel,
                            Message::CopyOtaLink(true),
                        ),
                    ]
                    .spacing(8),
                ]
                .spacing(6)
                .width(FillPortion(1)),
            );
        }

        column![
            row![
                text(&state.catalog_status_text)
                    .size(11)
                    .color(if gate_blocked {
                        theme::AMBER_TEXT
                    } else {
                        theme::TEXT_MUTED
                    }),
                space().width(Fill),
                action_button(
                    if state.catalog_fetching {
                        "Fetching…"
                    } else {
                        "Fetch versions"
                    },
                    Some(&icons::DOWNLOAD),
                    ota_enabled && !state.catalog_fetching,
                    Message::FetchCatalog,
                ),
            ]
            .align_y(Center),
            catalog_columns,
        ]
        .spacing(8)
        .into()
    };

    let ota_hint_text = if gate_blocked {
        "Complete Bloat files (step 02) before starting a build; OTA selection and downloads remain available."
    } else {
        state.source_hint()
    };

    let card_03 = container(
        column![
            row![
                section_badge("03"),
                text("OTA source")
                    .size(17)
                    .font(theme::FONT_BOLD)
                    .color(theme::TEXT_HEADING),
                space().width(Fill),
                segmented,
            ]
            .spacing(9)
            .align_y(Center),
            ota_body,
            text(ota_hint_text)
                .width(Fill)
                .size(12)
                .color(if gate_blocked {
                    theme::AMBER_TEXT
                } else {
                    theme::TEXT_DIM
                }),
        ]
        .spacing(10),
    )
    .width(Fill)
    .padding([15, 18])
    .style(theme::card_style);

    let mut page_col = column![top_row, card_03].spacing(12);

    // 04 Vulnerable ABL (OPPO Find X9 Ultra only)
    if state.requires_abl_choice() {
        let abl_note = match state.abl_choice {
            1 => "Yes — flasher will pack the vulnerable ABL 16.0.6.",
            0 => "No — flasher will omit the vulnerable ABL.",
            _ => "Select Yes or No before building.",
        };
        let card_04 = container(
            row![
                section_badge("04"),
                text("Vulnerable ABL")
                    .size(16)
                    .font(theme::FONT_BOLD)
                    .color(theme::TEXT_HEADING),
                text(abl_note).size(13).color(if state.abl_choice == -1 {
                    theme::AMBER_TEXT
                } else {
                    theme::TEXT_MUTED
                }),
                space().width(Fill),
                text("Pack ABL 16.0.6?")
                    .size(13)
                    .font(theme::FONT_SEMIBOLD)
                    .color(theme::TEXT_MUTED),
                pill_button(
                    "Yes",
                    state.abl_choice == 1,
                    ota_enabled,
                    Message::SelectAbl(1),
                ),
                pill_button(
                    "No",
                    state.abl_choice == 0,
                    ota_enabled,
                    Message::SelectAbl(0),
                ),
            ]
            .spacing(10)
            .align_y(Center),
        )
        .width(Fill)
        .padding([11, 18])
        .style(theme::card_style);
        page_col = page_col.push(card_04);
    }

    page_col = page_col.push(space().height(Fill));

    // Bottom action dock
    let mut out_input = text_input("Output folder", &state.output_dir)
        .width(Fill)
        .padding([9, 12])
        .size(13)
        .style(theme::input_style(false));
    if unlocked {
        out_input = out_input.on_input(Message::OutputDirChanged);
    }

    let mut zip_cb = checkbox(state.zip_output)
        .label("ZIP build")
        .size(17)
        .spacing(8)
        .text_size(14)
        .font(theme::FONT_SEMIBOLD)
        .style(theme::checkbox_style);
    if unlocked {
        zip_cb = zip_cb.on_toggle(Message::ToggleZip);
    }

    let build_ready = unlocked && state.build_requirements_error().is_none();
    let mut dock_row = row![
        text("Save to")
            .size(13)
            .font(theme::FONT_SEMIBOLD)
            .color(theme::TEXT_MUTED),
        out_input,
        action_button("Browse", Some(&icons::FOLDER), unlocked, Message::BrowseOutput),
        zip_cb,
        primary_button(
            "Build package",
            Some(&icons::ARROW),
            build_ready,
            Message::BuildPackage,
        ),
    ]
    .spacing(10)
    .align_y(Center);

    if state.output_available {
        dock_row = dock_row.push(action_button(
            "View output",
            Some(&icons::TERMINAL),
            true,
            Message::Navigate(Page::Output),
        ));
    }

    let dock = container(dock_row)
        .width(Fill)
        .padding([12, 16])
        .style(theme::dock_style);

    page_col.push(dock).height(Fill).into()
}

fn view_history_page(state: &AppState) -> Element<'_, Message> {
    let header_bar = row![
        text("Recent packages")
            .size(17)
            .font(theme::FONT_SEMIBOLD)
            .color(theme::TEXT_HEADING),
        space().width(Fill),
        action_button("Refresh", Some(&icons::REFRESH), true, Message::RefreshHistory),
    ]
    .align_y(Center);

    let col_header = container(
        row![
            text("PACKAGE").size(11).font(theme::FONT_SEMIBOLD).color(theme::TEXT_DIM).width(FillPortion(4)),
            text("REGION").size(11).font(theme::FONT_SEMIBOLD).color(theme::TEXT_DIM).width(FillPortion(1)),
            text("VERSION").size(11).font(theme::FONT_SEMIBOLD).color(theme::TEXT_DIM).width(FillPortion(2)),
            text("CREATED").size(11).font(theme::FONT_SEMIBOLD).color(theme::TEXT_DIM).width(FillPortion(2)),
        ]
        .padding([8, 12]),
    )
    .width(Fill)
    .style(theme::recessed_style);

    let list_area: Element<'_, Message> = if state.history_rows.is_empty() {
        container(
            text("No finished packages found in the output folder yet.")
                .size(13)
                .color(theme::TEXT_MUTED),
        )
        .width(Fill)
        .height(Fill)
        .align_x(Center)
        .align_y(Center)
        .into()
    } else {
        let mut rows_col = column![].spacing(6);
        for (idx, item) in state.history_rows.iter().enumerate() {
            let row_elem = button(
                row![
                    text(&item.title).size(13).font(theme::FONT_MEDIUM).width(FillPortion(4)),
                    text(&item.region)
                        .size(12)
                        .font(theme::FONT_MONO)
                        .width(FillPortion(1)),
                    text(&item.version).size(12).width(FillPortion(2)),
                    text(&item.created)
                        .size(12)
                        .color(theme::TEXT_MUTED)
                        .width(FillPortion(2)),
                ]
                .align_y(Center),
            )
            .width(Fill)
            .padding([11, 14])
            .style(theme::history_row_button_style(idx % 2 == 1))
            .on_press(Message::OpenHistoryFolder(item.folder.clone()));
            rows_col = rows_col.push(row_elem);
        }
        scrollable(rows_col)
            .width(Fill)
            .height(Fill)
            .style(theme::scrollable_style)
            .into()
    };

    container(
        column![
            header_bar,
            col_header,
            list_area,
            text("Click any package row to open its output folder.")
                .size(11)
                .color(theme::TEXT_DIM),
        ]
        .spacing(12)
        .height(Fill),
    )
    .width(Fill)
    .height(Fill)
    .padding(22)
    .style(theme::card_style)
    .into()
}

fn view_env_page(state: &AppState) -> Element<'_, Message> {
    let unlocked = !state.is_busy() && !state.dialog_open;
    let catalog_summary = format!(
        "{} supported device, flasher and region combinations across {} devices",
        state.catalog.builders.len(),
        state.devices.len()
    );

    let telemetry_rows = [
        ("APP VERSION", format!("v{APP_VERSION}")),
        ("GUI ENGINE", current_backend_label().to_string()),
        ("ARCHITECTURE", std::env::consts::ARCH.to_string()),
        (
            "BUNDLED TOOLS",
            String::from("otaripper 3.5.0  ·  lpmake  ·  avbtool  ·  fastzip  ·  aria2c 1.37"),
        ),
        ("WORKFLOW CATALOG", catalog_summary),
        ("OUTPUT FREE SPACE", state.cached_free_space()),
    ];

    let mut kv_col = column![
        text("Runtime & bundled toolchain")
            .size(17)
            .font(theme::FONT_SEMIBOLD)
            .color(theme::TEXT_HEADING),
        text("Verify local extraction, packing, compression, and download binaries.")
            .size(13)
            .color(theme::TEXT_MUTED),
        space().height(6),
    ]
    .spacing(8);

    for (k, v) in telemetry_rows {
        kv_col = kv_col.push(
            row![
                text(k).size(11).font(theme::FONT_SEMIBOLD).color(theme::TEXT_DIM).width(190),
                text(v).size(13).color(theme::TEXT_PRIMARY).width(Fill),
            ]
            .align_y(Center),
        );
    }

    kv_col = kv_col
        .push(rule::horizontal(1))
        .push(
            row![
                primary_button(
                    "Check setup",
                    Some(&icons::CHECK),
                    unlocked,
                    Message::CheckSetup,
                ),
                action_button(
                    "Run pipeline self-test",
                    Some(&icons::TERMINAL),
                    unlocked,
                    Message::RunSelfTest,
                ),
            ]
            .spacing(10),
        )
        .push(
            text("Self-test creates synthetic OTAs and exercises real extraction, sparse images, vbmeta, and ZIP integrity checks.")
                .size(11)
                .color(theme::TEXT_DIM),
        )
        .push(rule::horizontal(1))
        .push(
            text(&state.update_status_text)
                .size(12)
                .color(if state.update_info.is_some() {
                    theme::EMERALD_TEXT
                } else {
                    theme::TEXT_MUTED
                }),
        );

    let mut update_row = row![action_button(
        if state.update_checking {
            "Checking releases…"
        } else {
            "Check for updates"
        },
        Some(&icons::CLOCK),
        !state.update_checking,
        Message::CheckUpdates,
    )]
    .spacing(10);

    if state.update_info.is_some() {
        update_row = update_row.push(action_button(
            "Open release download",
            Some(&icons::DOWNLOAD),
            true,
            Message::OpenUpdateRelease,
        ));
    }
    kv_col = kv_col.push(update_row);

    container(
        scrollable(kv_col)
            .width(Fill)
            .height(Fill)
            .style(theme::scrollable_style),
    )
    .width(Fill)
    .height(Fill)
    .padding(24)
    .style(theme::card_style)
    .into()
}

fn view_output_page(state: &AppState) -> Element<'_, Message> {
    let busy = state.is_busy();
    let cancel_requested = state
        .active_task
        .as_ref()
        .is_some_and(|t| t.cancel_requested);

    let status_bar = row![
        text(&state.task_status)
            .size(17)
            .font(theme::FONT_BOLD)
            .color(theme::TEXT_HEADING),
        space().width(Fill),
        text(&state.elapsed_text)
            .size(13)
            .font(theme::FONT_MONO_BOLD)
            .color(theme::TEXT_MUTED),
    ]
    .align_y(Center);

    let progress_val = if state.progress_indeterminate {
        0.18 + 0.72 * (0.5 - 0.5 * (state.anim_phase * TAU).cos())
    } else {
        state.progress_value.clamp(0.0, 1.0)
    };
    let bar = progress_bar(0.0..=1.0, progress_val)
        .length(Fill)
        .girth(6)
        .style(theme::progress_style);

    let mut steps_row = row![].spacing(8);
    for (idx, label) in STEP_LABELS.iter().enumerate() {
        let st = state.step_states[idx];
        let pill = container(
            row![
                text(match st {
                    2 => "✓",
                    1 => "●",
                    _ => "○",
                })
                .size(11)
                .line_height(1.0)
                .align_y(Center),
                text(*label).size(12).line_height(1.0).align_y(Center),
            ]
            .spacing(6)
            .align_y(Center),
        )
        .padding([6, 12])
        .align_y(Center)
        .style(move |_| match st {
            1 => theme::pill_badge_style(
                theme::COBALT_TINT,
                theme::COBALT,
                theme::COBALT_GLOW_TEXT,
                99.0,
            ),
            2 => theme::pill_badge_style(theme::EMERALD_BG, theme::EMERALD_BORDER, theme::EMERALD_TEXT, 99.0),
            _ => theme::pill_badge_style(theme::BG_RECESSED, theme::BORDER_HAIRLINE, theme::TEXT_DIM, 99.0),
        });
        steps_row = steps_row.push(pill);
    }

    let console_box = container(
        column![
            row![
                icons::render(&icons::TERMINAL, 14.0, theme::COBALT_GLOW_TEXT),
                text("Worker log stream")
                    .size(14)
                    .font(theme::FONT_BOLD)
                    .color(theme::TEXT_HEADING),
                space().width(Fill),
                quiet_button(
                    "Save log",
                    &icons::FILE,
                    false,
                    None,
                    !state.log_text.is_empty(),
                    Message::SaveLog,
                ),
            ]
            .spacing(8)
            .align_y(Center),
            scrollable(
                container(
                    text(if state.log_text.is_empty() {
                        "Waiting for worker output…"
                    } else {
                        &state.log_text
                    })
                    .size(13)
                    .font(theme::FONT_MONO)
                    .color(iced::color!(0xDCE7F5)),
                )
                .width(Fill)
                .padding([6, 4]),
            )
            .width(Fill)
            .height(Fill)
            .style(theme::scrollable_style),
        ]
        .spacing(8)
        .height(Fill),
    )
    .width(FillPortion(3))
    .height(Fill)
    .padding(14)
    .style(theme::console_style);

    let is_cos = coloros(state.device_code(), &state.region);
    let summary_card = container(
        column![
            text("PACKAGE SUMMARY")
                .size(11)
                .font(theme::FONT_SEMIBOLD)
                .color(theme::TEXT_DIM),
            text(&state.device)
                .size(20)
                .font(theme::FONT_BOLD)
                .color(theme::TEXT_HEADING),
            text(&state.kind).size(12).color(theme::TEXT_MUTED),
            rule::horizontal(1),
            row![
                text("System").size(12).color(theme::TEXT_MUTED),
                space().width(Fill),
                text(if is_cos { "ColorOS" } else { "OxygenOS" })
                    .size(12)
                    .color(theme::TEXT_HEADING),
            ],
            row![
                text("Region").size(12).color(theme::TEXT_MUTED),
                space().width(Fill),
                text(region_display(&state.region))
                    .size(12)
                    .color(theme::TEXT_HEADING),
            ],
            row![
                text("Format").size(12).color(theme::TEXT_MUTED),
                space().width(Fill),
                text(if state.zip_output {
                    "ZIP + SHA-256"
                } else {
                    "Folder only"
                })
                .size(12)
                .color(theme::TEXT_HEADING),
            ],
            rule::horizontal(1),
            text(format!("Free disk space: {}", state.cached_free_space()))
                .size(11)
                .color(theme::TEXT_MUTED),
        ]
        .spacing(10),
    )
    .width(276)
    .padding(18)
    .style(theme::card_style);

    let bottom_actions = row![
        action_button(
            "Back to setup",
            Some(&icons::ARROW),
            true,
            Message::Navigate(Page::Setup),
        ),
        action_button(
            if cancel_requested {
                "Cancelling…"
            } else {
                "Cancel build"
            },
            Some(&icons::STOP),
            busy && !cancel_requested,
            Message::CancelTask,
        ),
        space().width(Fill),
        action_button(
            "Open output folder",
            Some(&icons::FOLDER),
            true,
            Message::OpenOutputFolder,
        ),
    ]
    .spacing(10)
    .align_y(Center);

    column![
        status_bar,
        bar,
        steps_row,
        row![console_box, summary_card].spacing(16).height(Fill),
        bottom_actions,
    ]
    .spacing(12)
    .height(Fill)
    .into()
}

fn view_docs_page(state: &AppState) -> Element<'_, Message> {
    let doc_tabs = container(
        row![
            pill_button(
                DocKind::Guide.label(),
                state.docs.active_doc == DocKind::Guide,
                true,
                Message::SwitchDocKind(DocKind::Guide),
            ),
            pill_button(
                DocKind::BloatStorage.label(),
                state.docs.active_doc == DocKind::BloatStorage,
                true,
                Message::SwitchDocKind(DocKind::BloatStorage),
            ),
            pill_button(
                DocKind::Notices.label(),
                state.docs.active_doc == DocKind::Notices,
                true,
                Message::SwitchDocKind(DocKind::Notices),
            ),
        ]
        .spacing(4),
    )
    .padding(3)
    .style(theme::recessed_style);

    let topic_picker = pick_list(
        state.docs.topics.as_slice(),
        state.docs.selected_topic.as_ref(),
        Message::SelectDocTopic,
    )
    .placeholder("Jump to section…")
    .width(260)
    .padding([8, 12])
    .text_size(13)
    .font(theme::FONT_MEDIUM)
    .style(theme::pick_list_style)
    .menu_style(theme::pick_list_menu_style);

    let search_miss = !state.docs.search_query.trim().is_empty() && state.docs.matches.is_empty();
    let search_input = text_input("Find in document…", &state.docs.search_query)
        .on_input(Message::DocSearchChanged)
        .on_submit(Message::DocNextMatch)
        .padding([8, 12])
        .size(13)
        .width(Fill)
        .style(theme::input_style(search_miss));

    let match_summary = state.docs.match_summary();
    let preview = state
        .docs
        .active_match
        .and_then(|i| state.docs.matches.get(i))
        .map(|m| m.preview.as_str())
        .unwrap_or("");

    let mut toolbar = row![doc_tabs, topic_picker, search_input, action_button(
        "Next match",
        None,
        state.docs.matches.len() > 1,
        Message::DocNextMatch,
    )]
    .spacing(8)
    .align_y(Center);

    if !match_summary.is_empty() {
        toolbar = toolbar.push(
            text(match_summary)
                .size(12)
                .font(theme::FONT_MONO)
                .color(if search_miss {
                    theme::ROSE_TEXT
                } else {
                    theme::COBALT_GLOW_TEXT
                }),
        );
    }

    let mut md_style = markdown::Style::from_palette(theme::studio_theme().palette());
    md_style.font = theme::FONT_REGULAR;
    md_style.inline_code_font = theme::FONT_MONO;
    md_style.code_block_font = theme::FONT_MONO;
    let md_settings = markdown::Settings::with_text_size(16, md_style);
    let md_view = markdown::view(state.docs.content.items(), md_settings)
        .map(Message::DocLinkClicked);

    let doc_scroll = scrollable(
        container(md_view)
            .width(Fill)
            .padding([22, 26])
            .align_x(Left),
    )
    .id(state.doc_scroll_id.clone())
    .width(Fill)
    .height(Fill)
    .style(theme::scrollable_style);

    let mut docs_col = column![toolbar].spacing(10).height(Fill);
    if !preview.is_empty() {
        docs_col = docs_col.push(
            container(
                text(format!("Match: {preview}"))
                    .size(11)
                    .color(theme::AMBER_TEXT),
            )
            .padding([5, 10])
            .width(Fill)
            .style(|_| {
                theme::pill_badge_style(theme::AMBER_BG, theme::AMBER_BORDER, theme::AMBER_TEXT, 7.0)
            }),
        );
    }

    docs_col = docs_col.push(
        container(doc_scroll)
            .width(Fill)
            .height(Fill)
            .style(theme::card_style),
    );
    docs_col.into()
}

fn view_modal<'a>(modal: &'a ModalState) -> Element<'a, Message> {
    let (title, body, confirm_label, is_confirm) = match modal {
        ModalState::Alert { title, body } => (title.as_str(), body.as_str(), "OK", false),
        ModalState::ConfirmDeleteBloat { title, body, .. } => {
            (title.as_str(), body.as_str(), "Delete files", true)
        }
        ModalState::ConfirmCancelTask => (
            "Cancel active task?",
            "Stop the running FlasherBuilderWorker task and clean up temporary staging files?",
            "Stop task",
            true,
        ),
    };

    let mut actions = row![space().width(Fill)].spacing(10);
    if is_confirm {
        actions = actions.push(action_button("Cancel", None, true, Message::DismissModal));
    }
    actions = actions.push(primary_button(
        confirm_label,
        None,
        true,
        Message::ConfirmModal,
    ));

    let card = container(
        column![
            text(title)
                .size(20)
                .font(theme::FONT_BOLD)
                .color(theme::TEXT_HEADING),
            text(body).size(14).color(theme::TEXT_PRIMARY),
            space().height(4),
            actions,
        ]
        .spacing(12),
    )
    .width(460)
    .padding(24)
    .style(theme::modal_card_style);

    container(card)
        .width(Fill)
        .height(Fill)
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(theme::modal_backdrop_style)
        .into()
}
