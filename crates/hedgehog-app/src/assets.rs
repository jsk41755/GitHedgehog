use gpui_kit::assets::{Assets as KitAssets, icon_assets};
use gpui_kit::{AssetSource, Result, SharedString};
use std::borrow::Cow;

// Embed crisp Lucide branch/remote/tag/globe SVGs used in compact commit ref pills & sidebar.
icon_assets!(RefIconAssets, [GitBranch, Cloud, Tag, Globe]);

pub const HEDGEHOG_LOGO_PNG: &str = "icons/app-icon.png";
#[allow(dead_code)]
pub const HEDGEHOG_LOGO_SVG: &str = "icons/hedgehog.svg";
#[allow(dead_code)]
pub const HEDGEHOG_MARK_SVG: &str = "icons/hedgehog-mark.svg";

pub const HEDGEHOG_LOGO_PNG_BYTES: &[u8] = include_bytes!("../../../assets/icons/app-icon.png");
const HEDGEHOG_LOGO_BYTES: &[u8] = include_bytes!("../../../assets/icons/hedgehog.svg");
const HEDGEHOG_MARK_BYTES: &[u8] = include_bytes!("../../../assets/icons/hedgehog-mark.svg");

/// Combined AssetSource serving GitHedgehog's full-color PNG & SVG icons
/// alongside all GPUI Kit Lucide UI icons.
#[derive(Clone, Copy, Default)]
pub struct HedgehogAssets;

impl AssetSource for HedgehogAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match path {
            HEDGEHOG_LOGO_PNG => Ok(Some(Cow::Borrowed(HEDGEHOG_LOGO_PNG_BYTES))),
            HEDGEHOG_LOGO_SVG => Ok(Some(Cow::Borrowed(HEDGEHOG_LOGO_BYTES))),
            HEDGEHOG_MARK_SVG => Ok(Some(Cow::Borrowed(HEDGEHOG_MARK_BYTES))),
            _ => {
                if let Ok(Some(bytes)) = RefIconAssets.load(path) {
                    return Ok(Some(bytes));
                }
                KitAssets.load(path)
            }
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = KitAssets.list(path)?;
        for extra in RefIconAssets.list(path)? {
            if !items.contains(&extra) {
                items.push(extra);
            }
        }
        for custom in [HEDGEHOG_LOGO_PNG, HEDGEHOG_LOGO_SVG, HEDGEHOG_MARK_SVG] {
            if custom.starts_with(path) {
                items.push(custom.into());
            }
        }
        Ok(items)
    }
}
