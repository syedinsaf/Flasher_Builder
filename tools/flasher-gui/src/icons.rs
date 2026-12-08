use std::sync::LazyLock;

use iced::widget::svg;
use iced::{Color, ContentFit, Radians};

pub static ARROW: LazyLock<svg::Handle> =
    LazyLock::new(|| svg::Handle::from_memory(include_bytes!("../ui/icons/arrow.svg").as_slice()));
pub static BUILD: LazyLock<svg::Handle> =
    LazyLock::new(|| svg::Handle::from_memory(include_bytes!("../ui/icons/build.svg").as_slice()));
pub static CHECK: LazyLock<svg::Handle> =
    LazyLock::new(|| svg::Handle::from_memory(include_bytes!("../ui/icons/check.svg").as_slice()));
pub static CLOCK: LazyLock<svg::Handle> =
    LazyLock::new(|| svg::Handle::from_memory(include_bytes!("../ui/icons/clock.svg").as_slice()));
pub static DOWNLOAD: LazyLock<svg::Handle> = LazyLock::new(|| {
    svg::Handle::from_memory(include_bytes!("../ui/icons/download.svg").as_slice())
});
pub static FILE: LazyLock<svg::Handle> =
    LazyLock::new(|| svg::Handle::from_memory(include_bytes!("../ui/icons/file.svg").as_slice()));
pub static FOLDER: LazyLock<svg::Handle> =
    LazyLock::new(|| svg::Handle::from_memory(include_bytes!("../ui/icons/folder.svg").as_slice()));
pub static HELP: LazyLock<svg::Handle> =
    LazyLock::new(|| svg::Handle::from_memory(include_bytes!("../ui/icons/help.svg").as_slice()));
pub static LAYERS: LazyLock<svg::Handle> =
    LazyLock::new(|| svg::Handle::from_memory(include_bytes!("../ui/icons/layers.svg").as_slice()));
pub static LINK: LazyLock<svg::Handle> =
    LazyLock::new(|| svg::Handle::from_memory(include_bytes!("../ui/icons/link.svg").as_slice()));
pub static REFRESH: LazyLock<svg::Handle> = LazyLock::new(|| {
    svg::Handle::from_memory(include_bytes!("../ui/icons/refresh.svg").as_slice())
});
pub static SETTINGS: LazyLock<svg::Handle> = LazyLock::new(|| {
    svg::Handle::from_memory(include_bytes!("../ui/icons/settings.svg").as_slice())
});
pub static STOP: LazyLock<svg::Handle> =
    LazyLock::new(|| svg::Handle::from_memory(include_bytes!("../ui/icons/stop.svg").as_slice()));
pub static TERMINAL: LazyLock<svg::Handle> = LazyLock::new(|| {
    svg::Handle::from_memory(include_bytes!("../ui/icons/terminal.svg").as_slice())
});
pub static TRASH: LazyLock<svg::Handle> =
    LazyLock::new(|| svg::Handle::from_memory(include_bytes!("../ui/icons/trash.svg").as_slice()));

pub fn render<'a>(handle: &'static svg::Handle, size: f32, color: Color) -> svg::Svg<'a> {
    svg::Svg::new(handle.clone())
        .width(size)
        .height(size)
        .content_fit(ContentFit::Contain)
        .style(move |_theme, _status| svg::Style { color: Some(color) })
}

pub fn render_rotated<'a>(
    handle: &'static svg::Handle,
    size: f32,
    color: Color,
    angle_rad: f32,
) -> svg::Svg<'a> {
    render(handle, size, color).rotation(Radians(angle_rad))
}
