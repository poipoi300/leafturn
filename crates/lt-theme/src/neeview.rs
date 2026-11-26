//! Import of NeeView 46.3 theme files, `NeeView.Theme/1.0.0`.
//!
//! A NeeView theme names a colour for each of its keys
//! (`Styles/ThemeProfile.cs`). A value is a colour, another key, or nothing,
//! with an optional `/opacity` (`Styles/ThemeColor.cs`). `BasedOn` inherits a
//! built-in theme (`themes://DarkTheme.json`) or another file
//! (`Styles/ThemeManager.cs`, `ValidateBasedOn`). An empty value falls back:
//! a foreground or background to the window's, any other attribute to its
//! element's background (`ThemeProfile.GetDefaultColor`).
//!
//! The import keeps the theme editable. Every key becomes an entry of the
//! variant's `palette`, written as the file wrote it: a link is a
//! `$palette.<key>` reference and its opacity an alpha modifier (`Key/0.5`
//! becomes `$palette.Key / 0.5`), and a fallback is the reference it stands
//! for. Leafturn's reader tokens then refer to the palette, so editing one
//! NeeView key restyles every token that follows it.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Map, Value as Json, json};

use crate::{
    color,
    provenance::{Segment, key_lines},
    resolve::palette_name,
};

/// The format this module reads.
pub const FORMAT: &str = "NeeView.Theme/1.0.0";
/// The `BasedOn` prefix that names a theme bundled with NeeView.
const PROTOCOL: &str = "themes://";
/// What a file-based `BasedOn` chain may nest, beyond any real theme.
const MAX_DEPTH: usize = 16;

/// NeeView's bundled themes, which `themes://` names.
const BUILT_INS: [(&str, &str); 5] = [
    (
        "DarkTheme.json",
        include_str!("../data/neeview/DarkTheme.json"),
    ),
    (
        "LightTheme.json",
        include_str!("../data/neeview/LightTheme.json"),
    ),
    (
        "HighContrastTheme.json",
        include_str!("../data/neeview/HighContrastTheme.json"),
    ),
    (
        "DarkMonochromeTheme.json",
        include_str!("../data/neeview/DarkMonochromeTheme.json"),
    ),
    (
        "LightMonochromeTheme.json",
        include_str!("../data/neeview/LightMonochromeTheme.json"),
    ),
];

/// The keys NeeView 46.3 themes (`ThemeProfile.Keys`), in its order.
pub const KEYS: [&str; 96] = [
    "Window.Background",
    "Window.Foreground",
    "Window.Border",
    "Window.ActiveTitle",
    "Window.InactiveTitle",
    "Window.Dialog.Border",
    "Control.Background",
    "Control.Foreground",
    "Control.Border",
    "Control.GrayText",
    "Control.Accent",
    "Control.AccentText",
    "Control.Danger",
    "Control.DangerText",
    "Control.Focus",
    "Control.MouseOver.Background",
    "Item.Separator",
    "Item.MouseOver.Background",
    "Item.MouseOver.Border",
    "Item.Selected.Background",
    "Item.Selected.Border",
    "Item.Inactive.Background",
    "Item.Inactive.Border",
    "Button.Background",
    "Button.Foreground",
    "Button.Border",
    "Button.MouseOver.Background",
    "Button.MouseOver.Border",
    "Button.Checked.Background",
    "Button.Checked.Border",
    "Button.Pressed.Background",
    "Button.Pressed.Border",
    "IconButton.Background",
    "IconButton.Foreground",
    "IconButton.Border",
    "IconButton.MouseOver.Background",
    "IconButton.MouseOver.Border",
    "IconButton.Checked.Background",
    "IconButton.Checked.Border",
    "IconButton.Pressed.Background",
    "IconButton.Pressed.Border",
    "Slider.Background",
    "Slider.Foreground",
    "Slider.Border",
    "Slider.Thumb",
    "Slider.Thumb.MouseOver",
    "Slider.Track",
    "ScrollBar.Background",
    "ScrollBar.Foreground",
    "ScrollBar.Border",
    "ScrollBar.MouseOver",
    "ScrollBar.Pressed",
    "TextBox.Background",
    "TextBox.Foreground",
    "TextBox.Border",
    "TextBox.MouseOver.Background",
    "Menu.Background",
    "Menu.Foreground",
    "Menu.Border",
    "Menu.Separator",
    "SideBar.Background",
    "SideBar.Foreground",
    "SideBar.Border",
    "Panel.Background",
    "Panel.Foreground",
    "Panel.Border",
    "Panel.Header",
    "Panel.Note",
    "Panel.Separator",
    "Panel.Splitter",
    "MenuBar.Background",
    "MenuBar.Foreground",
    "MenuBar.Border",
    "MenuBar.Address.Background",
    "MenuBar.Address.Border",
    "BottomBar.Background",
    "BottomBar.Foreground",
    "BottomBar.Border",
    "BottomBar.Slider.Background",
    "BottomBar.Slider.Foreground",
    "BottomBar.Slider.Border",
    "BottomBar.Slider.Thumb",
    "BottomBar.Slider.Thumb.MouseOver",
    "BottomBar.Slider.Track",
    "Toast.Background",
    "Toast.Foreground",
    "Toast.Border",
    "Notification.Background",
    "Notification.Foreground",
    "Thumbnail.Background",
    "Thumbnail.Foreground",
    "SelectedMark.Foreground",
    "CheckIcon.Foreground",
    "BookmarkIcon.Foreground",
    "PlaylistItemIcon.Foreground",
    "Tag.Background",
];

/// `ThemeProfile._defaultColors`: what an empty value of these keys is.
const DEFAULT_COLORS: [(&str, [u8; 4]); 5] = [
    ("Control.Accent", [0x11, 0x88, 0xDD, 0xFF]),
    ("Control.AccentText", [0xFF; 4]),
    ("Control.Danger", [0xE8, 0x11, 0x23, 0xFF]),
    ("Control.DangerText", [0xFF; 4]),
    ("Tag.Background", [0xA0, 0xA0, 0xA0, 0xFF]),
];

/// WPF's named colours (`System.Windows.Media.Colors`), which a NeeView value
/// may use in any case. `Transparent` is white with no alpha.
const NAMED: &[(&str, [u8; 3])] = &[
    ("aliceblue", [240, 248, 255]),
    ("antiquewhite", [250, 235, 215]),
    ("aqua", [0, 255, 255]),
    ("aquamarine", [127, 255, 212]),
    ("azure", [240, 255, 255]),
    ("beige", [245, 245, 220]),
    ("bisque", [255, 228, 196]),
    ("black", [0, 0, 0]),
    ("blanchedalmond", [255, 235, 205]),
    ("blue", [0, 0, 255]),
    ("blueviolet", [138, 43, 226]),
    ("brown", [165, 42, 42]),
    ("burlywood", [222, 184, 135]),
    ("cadetblue", [95, 158, 160]),
    ("chartreuse", [127, 255, 0]),
    ("chocolate", [210, 105, 30]),
    ("coral", [255, 127, 80]),
    ("cornflowerblue", [100, 149, 237]),
    ("cornsilk", [255, 248, 220]),
    ("crimson", [220, 20, 60]),
    ("cyan", [0, 255, 255]),
    ("darkblue", [0, 0, 139]),
    ("darkcyan", [0, 139, 139]),
    ("darkgoldenrod", [184, 134, 11]),
    ("darkgray", [169, 169, 169]),
    ("darkgreen", [0, 100, 0]),
    ("darkkhaki", [189, 183, 107]),
    ("darkmagenta", [139, 0, 139]),
    ("darkolivegreen", [85, 107, 47]),
    ("darkorange", [255, 140, 0]),
    ("darkorchid", [153, 50, 204]),
    ("darkred", [139, 0, 0]),
    ("darksalmon", [233, 150, 122]),
    ("darkseagreen", [143, 188, 143]),
    ("darkslateblue", [72, 61, 139]),
    ("darkslategray", [47, 79, 79]),
    ("darkturquoise", [0, 206, 209]),
    ("darkviolet", [148, 0, 211]),
    ("deeppink", [255, 20, 147]),
    ("deepskyblue", [0, 191, 255]),
    ("dimgray", [105, 105, 105]),
    ("dodgerblue", [30, 144, 255]),
    ("firebrick", [178, 34, 34]),
    ("floralwhite", [255, 250, 240]),
    ("forestgreen", [34, 139, 34]),
    ("fuchsia", [255, 0, 255]),
    ("gainsboro", [220, 220, 220]),
    ("ghostwhite", [248, 248, 255]),
    ("gold", [255, 215, 0]),
    ("goldenrod", [218, 165, 32]),
    ("gray", [128, 128, 128]),
    ("green", [0, 128, 0]),
    ("greenyellow", [173, 255, 47]),
    ("honeydew", [240, 255, 240]),
    ("hotpink", [255, 105, 180]),
    ("indianred", [205, 92, 92]),
    ("indigo", [75, 0, 130]),
    ("ivory", [255, 255, 240]),
    ("khaki", [240, 230, 140]),
    ("lavender", [230, 230, 250]),
    ("lavenderblush", [255, 240, 245]),
    ("lawngreen", [124, 252, 0]),
    ("lemonchiffon", [255, 250, 205]),
    ("lightblue", [173, 216, 230]),
    ("lightcoral", [240, 128, 128]),
    ("lightcyan", [224, 255, 255]),
    ("lightgoldenrodyellow", [250, 250, 210]),
    ("lightgray", [211, 211, 211]),
    ("lightgreen", [144, 238, 144]),
    ("lightpink", [255, 182, 193]),
    ("lightsalmon", [255, 160, 122]),
    ("lightseagreen", [32, 178, 170]),
    ("lightskyblue", [135, 206, 250]),
    ("lightslategray", [119, 136, 153]),
    ("lightsteelblue", [176, 196, 222]),
    ("lightyellow", [255, 255, 224]),
    ("lime", [0, 255, 0]),
    ("limegreen", [50, 205, 50]),
    ("linen", [250, 240, 230]),
    ("magenta", [255, 0, 255]),
    ("maroon", [128, 0, 0]),
    ("mediumaquamarine", [102, 205, 170]),
    ("mediumblue", [0, 0, 205]),
    ("mediumorchid", [186, 85, 211]),
    ("mediumpurple", [147, 112, 219]),
    ("mediumseagreen", [60, 179, 113]),
    ("mediumslateblue", [123, 104, 238]),
    ("mediumspringgreen", [0, 250, 154]),
    ("mediumturquoise", [72, 209, 204]),
    ("mediumvioletred", [199, 21, 133]),
    ("midnightblue", [25, 25, 112]),
    ("mintcream", [245, 255, 250]),
    ("mistyrose", [255, 228, 225]),
    ("moccasin", [255, 228, 181]),
    ("navajowhite", [255, 222, 173]),
    ("navy", [0, 0, 128]),
    ("oldlace", [253, 245, 230]),
    ("olive", [128, 128, 0]),
    ("olivedrab", [107, 142, 35]),
    ("orange", [255, 165, 0]),
    ("orangered", [255, 69, 0]),
    ("orchid", [218, 112, 214]),
    ("palegoldenrod", [238, 232, 170]),
    ("palegreen", [152, 251, 152]),
    ("paleturquoise", [175, 238, 238]),
    ("palevioletred", [219, 112, 147]),
    ("papayawhip", [255, 239, 213]),
    ("peachpuff", [255, 218, 185]),
    ("peru", [205, 133, 63]),
    ("pink", [255, 192, 203]),
    ("plum", [221, 160, 221]),
    ("powderblue", [176, 224, 230]),
    ("purple", [128, 0, 128]),
    ("red", [255, 0, 0]),
    ("rosybrown", [188, 143, 143]),
    ("royalblue", [65, 105, 225]),
    ("saddlebrown", [139, 69, 19]),
    ("salmon", [250, 128, 114]),
    ("sandybrown", [244, 164, 96]),
    ("seagreen", [46, 139, 87]),
    ("seashell", [255, 245, 238]),
    ("sienna", [160, 82, 45]),
    ("silver", [192, 192, 192]),
    ("skyblue", [135, 206, 235]),
    ("slateblue", [106, 90, 205]),
    ("slategray", [112, 128, 144]),
    ("snow", [255, 250, 250]),
    ("springgreen", [0, 255, 127]),
    ("steelblue", [70, 130, 180]),
    ("tan", [210, 180, 140]),
    ("teal", [0, 128, 128]),
    ("thistle", [216, 191, 216]),
    ("tomato", [255, 99, 71]),
    ("turquoise", [64, 224, 208]),
    ("violet", [238, 130, 238]),
    ("wheat", [245, 222, 179]),
    ("white", [255, 255, 255]),
    ("whitesmoke", [245, 245, 245]),
    ("yellow", [255, 255, 0]),
    ("yellowgreen", [154, 205, 50]),
];

/// How the reader tokens follow an imported theme.
const TOKENS: [(&str, &str); 8] = [
    ("viewer.background", "Window.Background"),
    ("osd.background", "Panel.Background"),
    ("osd.foreground", "Panel.Foreground"),
    ("list.current.background", "Item.Selected.Background"),
    ("list.current.indicator", "Control.Accent"),
    ("list.focus.border", "Control.Focus"),
    ("list.hover.background", "Item.MouseOver.Background"),
    ("list.pressed.background", "Item.Selected.Background"),
];

/// One key's value, as `ThemeColor.Parse` reads it.
#[derive(Clone, Debug, PartialEq)]
enum Entry {
    /// Empty: the key's fallback.
    Default,
    /// A colour, and the opacity applied to it.
    Color([u8; 4], f64),
    /// Another key, and the opacity applied to its colour.
    Link(String, f64),
}

/// Where a merged entry was written.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Written {
    /// In the imported file, on this line.
    File(Option<usize>),
    /// In the theme `BasedOn` names, on this line.
    Base(String, Option<usize>),
    /// Nowhere: NeeView's built-in default profile.
    Defaults,
}

/// A theme's keys after inheritance, in NeeView's merge order.
type Merged = Vec<(String, (Entry, Written))>;

/// A theme file read, before inheritance.
struct Profile {
    based_on: Option<String>,
    colors: Vec<(String, Entry)>,
    lines: HashMap<Vec<Segment>, usize>,
}

/// A NeeView theme, imported.
#[derive(Clone, Debug, PartialEq)]
pub struct Imported {
    /// A Leafturn theme set with one variant. Its `palette` holds every
    /// NeeView key and its `leafturn` tokens refer to them.
    pub document: Json,
    /// The colour NeeView itself paints for every key, as straight sRGB.
    pub colors: BTreeMap<String, [u8; 4]>,
    /// Where each palette entry was written: the line of the imported file,
    /// or the inherited file and its line. `None` and no file for NeeView's
    /// built-in defaults.
    pub origins: BTreeMap<String, (Option<usize>, Option<String>)>,
}

/// Whether a parsed document declares itself a NeeView theme.
#[must_use]
pub fn is_neeview(document: &Json) -> bool {
    document
        .get("Format")
        .and_then(Json::as_str)
        .is_some_and(|format| format.starts_with("NeeView.Theme/"))
}

/// Imports a NeeView theme named `name`. `based_on` reads the theme a
/// file-based `BasedOn` names; `themes://` themes are bundled.
///
/// # Errors
///
/// Describes the first problem: a format other than 1.x, a value that is not
/// a colour, a key or empty, an opacity outside 0 to 1, a reference to no
/// key, a circular reference, or a `BasedOn` that cannot be read or loops.
pub fn import(
    bytes: &[u8],
    name: &str,
    based_on: impl FnMut(&str) -> Result<Vec<u8>, String>,
) -> Result<Imported, String> {
    let (document, _) = lt_json::parse(bytes).map_err(|error| error.to_string())?;
    let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
    import_parsed(&document, text, name, based_on)
}

pub(crate) fn import_parsed(
    document: &Json,
    text: &str,
    name: &str,
    mut based_on: impl FnMut(&str) -> Result<Vec<u8>, String>,
) -> Result<Imported, String> {
    let profile = profile(document, text)?;
    let top_based_on = profile.based_on.clone();
    let merged = inherit(profile, &mut based_on, &mut Vec::new())?;
    let resolver = Resolver {
        entries: merged.iter().map(|(k, (e, _))| (k.as_str(), e)).collect(),
    };
    let mut colors = BTreeMap::new();
    let mut palette = Map::new();
    let mut origins = BTreeMap::new();
    // Every key NeeView themes, as `ThemeProfile.Validate` resolves them,
    // then any other key the theme set, then whatever those refer to.
    let mut pending: Vec<String> = KEYS
        .iter()
        .map(|key| (*key).to_owned())
        .chain(merged.iter().map(|(key, _)| key.clone()))
        .collect();
    let mut index = 0;
    while index < pending.len() {
        let key = pending[index].clone();
        index += 1;
        if palette.contains_key(&key) {
            continue;
        }
        if !palette_name(&key) {
            return Err(format!("{key}: not a name Leafturn can keep"));
        }
        let color = resolver
            .color(&key, 1.0, &mut Vec::new())
            .map_err(|error| format!("{key}: {error}"))?;
        colors.insert(key.clone(), color);
        let (entry, written) = merged
            .iter()
            .find(|(k, _)| *k == key)
            .map_or((&Entry::Default, &Written::Defaults), |(_, (e, w))| (e, w));
        let expression = expression(&key, entry)?;
        if let Some(target) = expression
            .strip_prefix("$palette.")
            .map(|rest| rest.split(" / ").next().unwrap_or(rest))
        {
            pending.push(target.to_owned());
        }
        palette.insert(key.clone(), Json::String(expression));
        origins.insert(
            key,
            match written {
                Written::File(line) => (*line, None),
                Written::Base(file, line) => (*line, Some(file.clone())),
                Written::Defaults => (None, Some("NeeView defaults".to_owned())),
            },
        );
    }
    let background = colors["Window.Background"];
    let foreground = colors["Window.Foreground"];
    let opaque = color::over(background, color::BLACK);
    let dark = color::contrast(opaque, color::WHITE) > color::contrast(opaque, color::BLACK);
    let tokens: Map<String, Json> = TOKENS
        .iter()
        .map(|(token, key)| ((*token).to_owned(), json!(format!("$palette.{key}"))))
        .collect();
    let document = json!({
        "name": name,
        "themes": [{
            "name": name,
            "mode": if dark { "dark" } else { "light" },
            "colors": {
                "background": color::hex(background),
                "foreground": color::hex(foreground),
            },
            "palette": palette,
            "leafturn": tokens,
            "neeview": {"format": FORMAT, "based_on": top_based_on},
        }],
    });
    Ok(Imported {
        document,
        colors,
        origins,
    })
}

fn profile(document: &Json, text: &str) -> Result<Profile, String> {
    let root = document
        .as_object()
        .ok_or("a NeeView theme must be an object")?;
    let format = root
        .get("Format")
        .and_then(Json::as_str)
        .ok_or("Format must name NeeView.Theme/1.0.0")?;
    let version = format
        .strip_prefix("NeeView.Theme/")
        .ok_or_else(|| format!("Format {format:?} is not a NeeView theme"))?;
    if version.split('.').next() != Some("1") {
        return Err(format!(
            "Format {format:?} is not supported; Leafturn reads {FORMAT}"
        ));
    }
    let based_on = match root.get("BasedOn") {
        None | Some(Json::Null) => None,
        Some(Json::String(based_on)) if based_on.trim().is_empty() => None,
        Some(Json::String(based_on)) => Some(based_on.trim().to_owned()),
        Some(_) => return Err("BasedOn must be a string".into()),
    };
    let colors = match root.get("Colors") {
        None | Some(Json::Null) => Vec::new(),
        Some(Json::Object(colors)) => colors
            .iter()
            .map(|(key, value)| {
                let text = match value {
                    Json::Null => None,
                    Json::String(text) => Some(text.as_str()),
                    _ => return Err(format!("Colors.{key}: expected a string")),
                };
                Ok((
                    key.clone(),
                    entry(text).map_err(|e| format!("Colors.{key}: {e}"))?,
                ))
            })
            .collect::<Result<_, String>>()?,
        Some(_) => return Err("Colors must be an object".into()),
    };
    Ok(Profile {
        based_on,
        colors,
        lines: key_lines(text),
    })
}

/// `ThemeColor.Parse`, with whitespace around each part allowed and an
/// opacity held to 0 to 1.
fn entry(text: Option<&str>) -> Result<Entry, String> {
    let Some(text) = text.filter(|text| !text.trim().is_empty()) else {
        return Ok(Entry::Default);
    };
    let mut parts = text.split('/');
    let token = parts.next().unwrap_or_default().trim();
    let opacity = match parts.next() {
        Some(opacity) => opacity
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|opacity| (0.0..=1.0).contains(opacity))
            .ok_or_else(|| format!("opacity {:?} must be a number from 0 to 1", opacity.trim()))?,
        None => 1.0,
    };
    if parts.next().is_some() {
        return Err(format!("{text:?} has more than one opacity"));
    }
    let link = token.split('.').count() > 1
        && token
            .split('.')
            .all(|word| !word.is_empty() && word.chars().all(|c| c.is_alphanumeric() || c == '_'));
    if link {
        return Ok(Entry::Link(token.to_owned(), opacity));
    }
    let color = parse_color(token).ok_or_else(|| format!("{token:?} is not a colour or a key"))?;
    Ok(Entry::Color(color, opacity))
}

/// The colours WPF's `ColorConverter` reads: `#AARRGGBB`, `#RRGGBB`,
/// `#ARGB`, `#RGB` and the named colours, as straight RGBA.
fn parse_color(token: &str) -> Option<[u8; 4]> {
    if let Some(digits) = token.strip_prefix('#') {
        if !digits.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let nibble = |i: usize| u8::from_str_radix(&digits[i..=i], 16).ok().map(|n| n * 17);
        let byte = |i: usize| u8::from_str_radix(&digits[i..i + 2], 16).ok();
        return match digits.len() {
            3 => Some([nibble(0)?, nibble(1)?, nibble(2)?, 255]),
            4 => Some([nibble(1)?, nibble(2)?, nibble(3)?, nibble(0)?]),
            6 => Some([byte(0)?, byte(2)?, byte(4)?, 255]),
            8 => Some([byte(2)?, byte(4)?, byte(6)?, byte(0)?]),
            _ => None,
        };
    }
    if token.eq_ignore_ascii_case("transparent") {
        return Some([255, 255, 255, 0]);
    }
    NAMED
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(token))
        .map(|&(_, [r, g, b])| [r, g, b, 255])
}

/// `AddOpacityToColor`: the alpha scaled, clamped and truncated as NeeView's
/// byte conversion does.
fn add_opacity([r, g, b, a]: [u8; 4], opacity: f64) -> [u8; 4] {
    if opacity == 1.0 {
        return [r, g, b, a];
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to the byte range first, then truncated like C#"
    )]
    let alpha = (f64::from(a) * opacity).clamp(0.0, 255.0) as u8;
    [r, g, b, alpha]
}

/// `ThemeProfile.Default`: what a theme without `BasedOn` starts from.
fn defaults() -> Merged {
    const GRAY: [u8; 4] = [0x80, 0x80, 0x80, 0xFF];
    let mut entries: Merged = KEYS
        .iter()
        .filter(|key| !key.ends_with("Foreground") && !key.ends_with("Background"))
        .map(|key| {
            (
                (*key).to_owned(),
                (Entry::Color(GRAY, 1.0), Written::Defaults),
            )
        })
        .collect();
    let link = |target: &str, opacity| Entry::Link(target.to_owned(), opacity);
    for (key, entry) in [
        ("Window.Background", Entry::Color(color::BLACK, 1.0)),
        ("Window.Foreground", Entry::Color(color::WHITE, 1.0)),
        ("Control.Accent", Entry::Color(color::WHITE, 1.0)),
        (
            "Control.MouseOver.Background",
            link("Control.Background", 1.0),
        ),
        ("Slider.Thumb.MouseOver", link("Slider.Thumb", 0.5)),
        (
            "TextBox.MouseOver.Background",
            link("TextBox.Background", 1.0),
        ),
        (
            "BottomBar.Slider.Thumb.MouseOver",
            link("BottomBar.Slider.Thumb", 0.5),
        ),
    ] {
        merge(&mut entries, key, entry, Written::Defaults);
    }
    entries
}

fn merge(entries: &mut Merged, key: &str, entry: Entry, written: Written) {
    match entries.iter_mut().find(|(k, _)| k == key) {
        Some((_, slot)) => *slot = (entry, written),
        None => entries.push((key.to_owned(), (entry, written))),
    }
}

/// `ValidateBasedOn`: the file's entries over those it inherits.
fn inherit(
    profile: Profile,
    based_on: &mut impl FnMut(&str) -> Result<Vec<u8>, String>,
    chain: &mut Vec<String>,
) -> Result<Merged, String> {
    let colors_path = |key: &str| vec![Segment::key("Colors"), Segment::key(key)];
    let mut entries = match &profile.based_on {
        None => defaults(),
        Some(name) if name.starts_with(PROTOCOL) => {
            let file = &name[PROTOCOL.len()..];
            let (_, text) = BUILT_INS
                .iter()
                .find(|(built_in, _)| built_in.eq_ignore_ascii_case(file))
                .ok_or_else(|| format!("BasedOn {name:?} is not a NeeView theme"))?;
            let (document, _) = lt_json::parse(text.as_bytes()).expect("bundled themes parse");
            // NeeView merges a bundled theme as it is, with no defaults.
            let base = self::profile(&document, text).expect("bundled themes are valid");
            base.colors
                .into_iter()
                .map(|(key, entry)| {
                    let line = base.lines.get(&colors_path(&key)).copied();
                    (key, (entry, Written::Base(name.clone(), line)))
                })
                .collect()
        }
        Some(name) => {
            if chain.iter().any(|seen| seen == name) {
                chain.push(name.clone());
                return Err(format!("circular BasedOn: {}", chain.join(" -> ")));
            }
            if chain.len() >= MAX_DEPTH {
                return Err(format!("BasedOn nests more than {MAX_DEPTH} themes"));
            }
            chain.push(name.clone());
            let bytes = based_on(name).map_err(|error| format!("BasedOn {name:?}: {error}"))?;
            let (document, _) =
                lt_json::parse(&bytes).map_err(|error| format!("BasedOn {name:?}: {error}"))?;
            let text = std::str::from_utf8(&bytes).map_err(|error| error.to_string())?;
            let base =
                self::profile(&document, text).map_err(|e| format!("BasedOn {name:?}: {e}"))?;
            let lines = base.lines.clone();
            inherit(base, based_on, chain)?
                .into_iter()
                .map(|(key, (entry, written))| {
                    let written = match written {
                        Written::File(_) => {
                            Written::Base(name.clone(), lines.get(&colors_path(&key)).copied())
                        }
                        other => other,
                    };
                    (key, (entry, written))
                })
                .collect()
        }
    };
    for (key, entry) in profile.colors {
        let line = profile.lines.get(&colors_path(&key)).copied();
        merge(&mut entries, &key, entry, Written::File(line));
    }
    Ok(entries)
}

/// The fallback NeeView paints for an empty `key`, as a palette expression.
fn fallback(key: &str) -> Result<String, String> {
    if let Some((_, color)) = DEFAULT_COLORS.iter().find(|(k, _)| *k == key) {
        return Ok(color::hex(*color));
    }
    let (name, role) = key
        .rsplit_once('.')
        .ok_or_else(|| format!("{key} has no attribute"))?;
    Ok(match (name, role) {
        ("Window", "Background") => color::hex(color::BLACK),
        ("Window", "Foreground") => color::hex(color::WHITE),
        (_, "Background" | "Foreground") => format!("$palette.Window.{role}"),
        _ => format!("$palette.{name}.Background"),
    })
}

/// A palette expression for one entry, keeping its link and opacity.
fn expression(key: &str, entry: &Entry) -> Result<String, String> {
    Ok(match entry {
        Entry::Default => fallback(key)?,
        Entry::Color(color, opacity) => color::hex(add_opacity(*color, *opacity)),
        Entry::Link(target, opacity) if *opacity == 1.0 => format!("$palette.{target}"),
        Entry::Link(target, opacity) => format!("$palette.{target} / {opacity}"),
    })
}

/// `ThemeProfile.GetColor`, which also catches loops through fallbacks.
struct Resolver<'a> {
    entries: HashMap<&'a str, &'a Entry>,
}

impl Resolver<'_> {
    fn color(
        &self,
        key: &str,
        opacity: f64,
        visiting: &mut Vec<String>,
    ) -> Result<[u8; 4], String> {
        if visiting.iter().any(|seen| seen == key) {
            visiting.push(key.to_owned());
            return Err(format!("circular reference: {}", visiting.join(" -> ")));
        }
        visiting.push(key.to_owned());
        let color = match self.entries.get(key) {
            Some(Entry::Color(color, own)) => Ok(add_opacity(*color, own * opacity)),
            Some(Entry::Link(target, own)) => self.color(target, own * opacity, visiting),
            Some(Entry::Default) | None => self.fallback(key, opacity, visiting),
        };
        visiting.pop();
        color
    }

    fn fallback(
        &self,
        key: &str,
        opacity: f64,
        visiting: &mut Vec<String>,
    ) -> Result<[u8; 4], String> {
        if let Some((_, color)) = DEFAULT_COLORS.iter().find(|(k, _)| *k == key) {
            return Ok(add_opacity(*color, opacity));
        }
        let (name, role) = key
            .rsplit_once('.')
            .ok_or_else(|| format!("{key} has no attribute"))?;
        match (name, role) {
            ("Window", "Background") => Ok(add_opacity(color::BLACK, opacity)),
            ("Window", "Foreground") => Ok(add_opacity(color::WHITE, opacity)),
            (_, "Background" | "Foreground") => {
                self.color(&format!("Window.{role}"), opacity, visiting)
            }
            _ if !self.entries.contains_key(key) && !KEYS.contains(&key) => {
                Err(format!("no such key {key}"))
            }
            _ => self.color(&format!("{name}.Background"), opacity, visiting),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_parse_as_neeviews_theme_color() {
        assert_eq!(entry(None), Ok(Entry::Default));
        assert_eq!(entry(Some("  ")), Ok(Entry::Default));
        assert_eq!(
            entry(Some("Window.ActiveTitle/0.5")),
            Ok(Entry::Link("Window.ActiveTitle".into(), 0.5))
        );
        assert_eq!(
            entry(Some(" Control.Accent / 0.15 ")),
            Ok(Entry::Link("Control.Accent".into(), 0.15))
        );
        assert_eq!(
            entry(Some("#80FF0000")),
            Ok(Entry::Color([255, 0, 0, 128], 1.0))
        );
        assert_eq!(
            entry(Some("Orange/0.5")),
            Ok(Entry::Color([255, 165, 0, 255], 0.5))
        );
        for (bad, message) in [
            ("#GG0000", "not a colour"),
            ("Window./0.5", "not a colour"),
            ("Red/1.5", "from 0 to 1"),
            ("Red/NaN", "from 0 to 1"),
            ("Red/0.5/0.5", "more than one"),
            ("sc#1,0,0,0", "not a colour"),
        ] {
            let error = entry(Some(bad)).unwrap_err();
            assert!(error.contains(message), "{bad}: {error}");
        }
    }

    #[test]
    fn colours_read_every_wpf_form() {
        assert_eq!(parse_color("#abc"), Some([0xAA, 0xBB, 0xCC, 0xFF]));
        assert_eq!(parse_color("#8abc"), Some([0xAA, 0xBB, 0xCC, 0x88]));
        assert_eq!(parse_color("#112233"), Some([0x11, 0x22, 0x33, 0xFF]));
        assert_eq!(parse_color("#44112233"), Some([0x11, 0x22, 0x33, 0x44]));
        assert_eq!(parse_color("TRANSPARENT"), Some([255, 255, 255, 0]));
        assert_eq!(parse_color("lightgray"), Some([0xD3, 0xD3, 0xD3, 0xFF]));
        assert_eq!(parse_color("#12345"), None);
        assert_eq!(parse_color("grey"), None);
        assert_eq!(parse_color("rebeccapurple"), None);
        assert_eq!(NAMED.len(), 140);
        assert_eq!(add_opacity([0, 0, 0, 255], 0.5), [0, 0, 0, 127]);
        assert_eq!(add_opacity([0, 0, 0, 200], 1.0), [0, 0, 0, 200]);
    }

    #[test]
    fn fallbacks_follow_get_default_color() {
        assert_eq!(fallback("Control.Accent").unwrap(), "#1188DD");
        assert_eq!(fallback("Window.Background").unwrap(), "#000000");
        assert_eq!(fallback("Window.Foreground").unwrap(), "#FFFFFF");
        assert_eq!(
            fallback("Panel.Foreground").unwrap(),
            "$palette.Window.Foreground"
        );
        assert_eq!(
            fallback("Panel.Border").unwrap(),
            "$palette.Panel.Background"
        );
        assert!(fallback("Lonely").unwrap_err().contains("no attribute"));
        assert_eq!(
            expression("X.Border", &Entry::Link("Control.Accent".into(), 0.25)).unwrap(),
            "$palette.Control.Accent / 0.25"
        );
    }
}
