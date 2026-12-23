//! The shadow under an icon on light glass (Settings › Dock, `dock_icon_shadow`, off by default): a white or light grey icon would
//! nearly vanish on it. The layer is made once per icon picture (`rf_win::dock::icon_shadow`), kept next to the picture and given back
//! to the toolkit with it; it is drawn under the icon at the icon's own rectangle, as opaque as the glass is light.

use std::sync::Arc;

use gpui::*;

use super::look::Palette;

/// How opaque the shadow is on glass with this palette, or `None` when it is not drawn at all (the switch is off, or the glass is dark
/// enough that the shadow would not be seen).
pub fn opacity(pal: Palette, cx: &App) -> Option<f32> {
    let on = cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_icon_shadow);
    (on && pal.mix > 0.01).then_some(pal.mix)
}

/// The shadow layer for `icon`'s picture (BGRA, as the dock's pictures are).
pub fn of(icon: &RenderImage) -> Option<Arc<RenderImage>> {
    let size = icon.size(0);
    let data = icon.as_bytes(0)?.to_vec();
    let icon = rf_win::thumbs::Bgra { width: size.width.0.max(0) as u32, height: size.height.0.max(0) as u32, data };
    super::icons::to_image(rf_win::dock::icon_shadow::shadow(&icon))
}

/// The layer as an element that fills its parent, to be put under the icon in a relative parent of the icon's size.
pub fn layer(shadow: Arc<RenderImage>, opacity: f32) -> Img {
    gpui::img(shadow).absolute().top_0().left_0().size_full().opacity(opacity)
}
