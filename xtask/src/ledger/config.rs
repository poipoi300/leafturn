//! The upstream `Config` property tree as `UserSetting.json` serialises it.

use serde_json::Value;

use crate::csharp::{ScanError, SourceTree};

use super::props::{self, Enums, JsonAccess, Kind, Property};

/// File that declares the root `Config` class.
pub const CONFIG: &str = "NeeView/Config/Config.cs";

/// One property of the tree, addressed by its dotted JSON path below `Config`.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    /// Dotted JSON path, for example `Book.WideRatio`.
    pub path: String,
    /// The property. Its `json` access is already narrowed by its ancestors.
    pub property: Property,
}

/// Walks `Config` depth first in declaration order.
///
/// Obsolete objects are listed without their children: an alias such as
/// `WindowTittle` repeats another subtree, and the rest are dead.
pub fn extract(tree: &SourceTree, enums: &mut Enums) -> Result<Vec<Node>, ScanError> {
    tree.require_in(CONFIG, "Config")?;
    let mut nodes = Vec::new();
    walk(
        tree,
        enums,
        "Config",
        "",
        JsonAccess::Rw,
        &mut vec!["Config".to_owned()],
        &mut nodes,
    )?;
    apply_constructor_defaults(&mut nodes);
    Ok(nodes)
}

fn apply_constructor_defaults(nodes: &mut [Node]) {
    // NeeView 46.3 copies these defaults from a fresh ProcessImageSettings:
    // https://github.com/neelabo/NeeView/blob/686a43362dc4b3c9f2ea014240dbba2d0e9fbcaa/NeeView/Config/ImageResizeFilterConfig.cs#L20-L30
    // In MagicScaler 0.15.0, Sharpen starts true and the unset mask has Amount 0.
    // An empty InnerSize yields ScaleRatio 0, so the mask getter takes the < 0.5 case.
    // https://github.com/saucecontrol/PhotoSauce/blob/9af284f48de413e52e7b7aa7076fcaa3bc0d9d7c/src/MagicScaler/Core/ProcessImageSettings.cs#L146-L165
    // https://github.com/saucecontrol/PhotoSauce/blob/9af284f48de413e52e7b7aa7076fcaa3bc0d9d7c/src/MagicScaler/Core/ProcessImageSettings.cs#L258-L267
    // https://github.com/saucecontrol/PhotoSauce/blob/9af284f48de413e52e7b7aa7076fcaa3bc0d9d7c/src/MagicScaler/Utilities/SettingUtil.cs#L32-L35
    for node in nodes {
        let (value, expr) = match node.path.as_str() {
            "ImageResizeFilter.IsUnsharpMaskEnabled" => (Value::from(true), "setting.Sharpen"),
            "ImageResizeFilter.UnsharpMask.Amount" => {
                (Value::from(40), "setting.UnsharpMask.Amount")
            }
            "ImageResizeFilter.UnsharpMask.Radius" => {
                (Value::from(1.5), "setting.UnsharpMask.Radius")
            }
            "ImageResizeFilter.UnsharpMask.Threshold" => {
                (Value::from(0), "setting.UnsharpMask.Threshold")
            }
            _ => continue,
        };
        node.property.default = Some(value);
        node.property.default_expr = Some(expr.to_owned());
    }
}

fn narrow(outer: JsonAccess, inner: JsonAccess) -> JsonAccess {
    match (outer, inner) {
        (JsonAccess::None, _) | (_, JsonAccess::None) => JsonAccess::None,
        (JsonAccess::Read, _) | (_, JsonAccess::Read) => JsonAccess::Read,
        (JsonAccess::Rw, JsonAccess::Rw) => JsonAccess::Rw,
    }
}

fn walk(
    tree: &SourceTree,
    enums: &mut Enums,
    class: &str,
    prefix: &str,
    access: JsonAccess,
    ancestors: &mut Vec<String>,
    nodes: &mut Vec<Node>,
) -> Result<(), ScanError> {
    for mut property in props::properties(tree, enums, class)? {
        let path = format!("{prefix}{}", property.name);
        property.json = narrow(access, property.json);
        let class = property
            .ty
            .rsplit('.')
            .next()
            .unwrap_or(&property.ty)
            .to_owned();
        if property.kind == Kind::Object && ancestors.contains(&class) {
            property.kind = Kind::Opaque;
        }
        let descend = property.kind == Kind::Object && property.obsolete.is_none();
        let access = property.json;
        nodes.push(Node {
            path: path.clone(),
            property,
        });
        if descend {
            ancestors.push(class.clone());
            walk(
                tree,
                enums,
                &class,
                &format!("{path}."),
                access,
                ancestors,
                nodes,
            )?;
            ancestors.pop();
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const CONFIG_TEXT: &str = r#"
        public enum PageMode { SinglePage, WidePage }
        public class Config : ObservableObject {
            public BookConfig Book { get; set; } = new BookConfig();
            [JsonIgnore(Condition = JsonIgnoreCondition.WhenWriting)]
            public EffectConfig Effect { get; set; } = new EffectConfig();
            public TitleConfig Title { get; set; } = new TitleConfig();
            [Obsolete("no used"), Alternative(nameof(Book), 39)]
            [JsonIgnore]
            public string? Pagemark { get { return null; } set { } }
            [Obsolete("no used"), Alternative(null, 46, ScriptErrorLevel.Warning)]
            [JsonIgnore]
            public ControlConfig Control { get; set; } = new ControlConfig();
            [Obsolete]
            public class ControlConfig { public bool IsSelected { get => false; set { } } }
            [Obsolete("Typo"), Alternative(nameof(Title), 39)]
            [JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingDefault)]
            public TitleConfig? Tittle { get { return this.Title; } set { if (value is not null) this.Title = value; } }
        }
        public partial class BookConfig : ObservableObject {
            private double _wideRatio = 1.0;
            private double _contentSpace = -1.0;
            public double WideRatio { get { return _wideRatio; } set { SetProperty(ref _wideRatio, value); } }
            public double ContentsSpace { get { return _contentSpace; } set { SetProperty(ref _contentSpace, value); } }
            public PageMode PageMode { get; set; } = PageMode.WidePage;
            public TreeNode Tree { get; set; } = new();
        }
        public class EffectConfig { public bool IsEnabled { get; set; } [JsonIgnore] public int Cache { get; set; } }
        public class TitleConfig { public string Format { get; set; } = "$Book"; }
        public class TreeNode { public string? Name { get; set; } public TreeNode? Child { get; set; } }
    "#;

    #[test]
    fn tree_lists_objects_before_their_children_with_dotted_paths() {
        let tree = SourceTree::from_texts([(CONFIG, CONFIG_TEXT)]);
        let mut enums = Enums::new();
        let nodes = extract(&tree, &mut enums).unwrap();
        let paths: Vec<_> = nodes
            .iter()
            .map(|n| (n.path.as_str(), n.property.kind, n.property.json))
            .collect();
        use JsonAccess::{None, Read, Rw};
        use Kind::{Bool, Double, Enum, Int, Object, Opaque, String};
        assert_eq!(
            paths,
            [
                ("Book", Object, Rw),
                ("Book.WideRatio", Double, Rw),
                ("Book.ContentsSpace", Double, Rw),
                ("Book.PageMode", Enum, Rw),
                ("Book.Tree", Object, Rw),
                ("Book.Tree.Name", String, Rw),
                ("Book.Tree.Child", Opaque, Rw),
                ("Effect", Object, Read),
                ("Effect.IsEnabled", Bool, Read),
                ("Effect.Cache", Int, None),
                ("Title", Object, Rw),
                ("Title.Format", String, Rw),
                ("Pagemark", String, None),
                ("Control", Object, None),
                ("Tittle", Object, Rw),
            ]
        );
        assert_eq!(
            nodes[2].property.default,
            Some(serde_json::Value::from(-1.0))
        );
        assert_eq!(
            nodes[14]
                .property
                .obsolete
                .as_ref()
                .unwrap()
                .alternative
                .as_deref(),
            Some("Title")
        );
        assert!(enums.contains_key("PageMode"));
    }

    #[test]
    fn image_resize_filter_uses_constructor_defaults() {
        let tree = SourceTree::from_texts([(
            CONFIG,
            r#"
            public class Config {
                [JsonIgnore(Condition = JsonIgnoreCondition.WhenWriting)]
                public ImageResizeFilterConfig ImageResizeFilter { get; set; } = new();
            }
            public class ImageResizeFilterConfig {
                public bool IsEnabled { get; set; } = false;
                public bool IsUnsharpMaskEnabled { get; set; }
                public UnsharpMaskConfig UnsharpMask { get; set; } = new();
            }
            public class UnsharpMaskConfig {
                public int Amount { get; set; } = 10;
                public double Radius { get; set; } = 2.0;
                public int Threshold { get; set; } = 3;
            }
            "#,
        )]);
        let nodes = extract(&tree, &mut Enums::new()).unwrap();
        let default = |path: &str| {
            let property = &nodes
                .iter()
                .find(|node| node.path == path)
                .unwrap()
                .property;
            (property.default.clone(), property.default_expr.as_deref())
        };
        use serde_json::json;
        assert_eq!(
            default("ImageResizeFilter.IsUnsharpMaskEnabled"),
            (Some(json!(true)), Some("setting.Sharpen"))
        );
        assert_eq!(
            default("ImageResizeFilter.UnsharpMask.Amount"),
            (Some(json!(40)), Some("setting.UnsharpMask.Amount"))
        );
        assert_eq!(
            default("ImageResizeFilter.UnsharpMask.Radius"),
            (Some(json!(1.5)), Some("setting.UnsharpMask.Radius"))
        );
        assert_eq!(
            default("ImageResizeFilter.UnsharpMask.Threshold"),
            (Some(json!(0)), Some("setting.UnsharpMask.Threshold"))
        );
        assert_eq!(
            default("ImageResizeFilter.IsEnabled"),
            (Some(json!(false)), Some("false"))
        );
    }

    #[test]
    fn missing_root_class_is_an_error() {
        let tree = SourceTree::from_texts([(CONFIG, "class Other { }")]);
        let error = extract(&tree, &mut Enums::new()).unwrap_err().to_string();
        assert_eq!(error, format!("type `Config` not found in {CONFIG}"));
    }
}
