//! Fails when `wit/lt-format@1/format.wit` and the Rust mirror drift.
//!
//! Data types are compared structurally: serde-reflection traces the Rust
//! types and wit-parser resolves the WIT, and every record field, enum case,
//! variant payload and flag must match by name and shape. Functions are
//! listed once below beside the Rust item that mirrors them, so a renamed or
//! removed trait method fails to compile and a new WIT function fails here.

use std::collections::BTreeMap;

use heck::{ToSnakeCase, ToUpperCamelCase};
use lt_format_api::{
    AccessClass, AlphaMode, Blend, ByteSource, Cicp, ColorInfo, ColorModel, DecodeModes,
    DecodeRequest, DecodeTarget, Description, Disposal, Entry, EntryKind, FormatProvider,
    FrameShape, FrameSink, FrameTiming, Level, Limit, ListPage, MediaClass, PixelFormat, PlayCount,
    ProbeResult, ProviderError, ProviderInfo, ReadError, Region, Session, WIT,
};
use serde_reflection::{
    ContainerFormat, Format, Named, Registry, Tracer, TracerConfig, VariantFormat,
};
use wit_parser::{Handle, Resolve, Type, TypeDefKind, TypeOwner};

fn rust_registry() -> Registry {
    let mut tracer = Tracer::new(TracerConfig::default());
    macro_rules! trace {
        ($($ty:ty),* $(,)?) => {$(tracer.trace_simple_type::<$ty>().unwrap();)*};
    }
    trace!(
        MediaClass,
        AccessClass,
        ProbeResult,
        ProviderInfo,
        PixelFormat,
        ColorModel,
        Cicp,
        ColorInfo,
        AlphaMode,
        FrameShape,
        Disposal,
        Blend,
        FrameTiming,
        PlayCount,
        DecodeModes,
        Description,
        Region,
        DecodeTarget,
        DecodeRequest,
        EntryKind,
        Entry,
        ListPage,
        Limit,
        ProviderError,
        ReadError,
        Level,
    );
    tracer.registry().unwrap()
}

fn resolve() -> Resolve {
    let mut resolve = Resolve::new();
    resolve.push_str("format.wit", WIT).unwrap();
    resolve
}

fn named<T>(name: &str, value: T) -> Named<T> {
    Named {
        name: name.into(),
        value,
    }
}

fn shape(resolve: &Resolve, ty: &Type) -> Format {
    match ty {
        Type::Bool => Format::Bool,
        Type::U8 => Format::U8,
        Type::U32 => Format::U32,
        Type::U64 => Format::U64,
        Type::String => Format::Str,
        Type::Id(id) => {
            let def = &resolve.types[*id];
            match &def.kind {
                TypeDefKind::List(inner) => Format::Seq(Box::new(shape(resolve, inner))),
                TypeDefKind::Option(inner) => Format::Option(Box::new(shape(resolve, inner))),
                TypeDefKind::Type(inner) => shape(resolve, inner),
                _ => Format::TypeName(def.name.as_deref().unwrap().to_upper_camel_case()),
            }
        }
        other => panic!("WIT type {other:?} has no mirror rule"),
    }
}

/// The WIT data types as the serde formats their mirrors must trace to.
fn wit_registry(resolve: &Resolve) -> Registry {
    let mut registry = Registry::new();
    for def in resolve.types.iter().map(|(_, def)| def) {
        let Some(name) = &def.name else { continue };
        let container = match &def.kind {
            TypeDefKind::Record(record) => ContainerFormat::Struct(
                record
                    .fields
                    .iter()
                    .map(|field| named(&field.name.to_snake_case(), shape(resolve, &field.ty)))
                    .collect(),
            ),
            TypeDefKind::Flags(flags) => ContainerFormat::Struct(
                flags
                    .flags
                    .iter()
                    .map(|flag| named(&flag.name.to_snake_case(), Format::Bool))
                    .collect(),
            ),
            TypeDefKind::Enum(cases) => ContainerFormat::Enum(
                (0..)
                    .zip(&cases.cases)
                    .map(|(index, case)| {
                        (
                            index,
                            named(&case.name.to_upper_camel_case(), VariantFormat::Unit),
                        )
                    })
                    .collect(),
            ),
            TypeDefKind::Variant(variant) => ContainerFormat::Enum(
                (0..)
                    .zip(&variant.cases)
                    .map(|(index, case)| {
                        let value = case.ty.as_ref().map_or(VariantFormat::Unit, |ty| {
                            VariantFormat::NewType(Box::new(shape(resolve, ty)))
                        });
                        (index, named(&case.name.to_upper_camel_case(), value))
                    })
                    .collect(),
            ),
            TypeDefKind::Resource | TypeDefKind::Handle(_) | TypeDefKind::Type(_) => continue,
            other => panic!("WIT type {name} of kind {other:?} has no mirror rule"),
        };
        registry.insert(name.to_upper_camel_case(), container);
    }
    registry
}

#[test]
fn every_wit_data_type_matches_its_rust_mirror() {
    let resolve = resolve();
    let wit = wit_registry(&resolve);
    let rust = rust_registry();
    assert_eq!(
        wit.keys().collect::<Vec<_>>(),
        rust.keys().collect::<Vec<_>>(),
        "WIT and Rust declare different data types"
    );
    for (name, expected) in &wit {
        assert_eq!(&rust[name], expected, "{name} drifted from the WIT");
    }
}

#[test]
fn every_wit_function_has_a_rust_mirror() {
    // Each entry names the WIT function and the Rust item that mirrors it.
    // `info` is cached by adapters at load; `log` is a host import that the
    // host implements and providers reach through their executor.
    let mirrors: BTreeMap<&str, &str> = BTreeMap::from([
        ("provider/info", stringify!(FormatProvider::info)),
        ("provider/probe", stringify!(FormatProvider::probe)),
        ("provider/open", stringify!(FormatProvider::open)),
        (
            "provider/[method]session.describe",
            stringify!(Session::describe),
        ),
        (
            "provider/[method]session.decode",
            stringify!(Session::decode),
        ),
        ("provider/[method]session.list", stringify!(Session::list)),
        (
            "provider/[method]session.open-member",
            stringify!(Session::read_member),
        ),
        (
            "provider/[method]member-byte-source.len",
            stringify!(ByteSource::len),
        ),
        (
            "provider/[method]member-byte-source.read-at",
            stringify!(ByteSource::read_at),
        ),
        (
            "source/[method]byte-source.len",
            stringify!(ByteSource::len),
        ),
        (
            "source/[method]byte-source.read-at",
            stringify!(ByteSource::read_at),
        ),
        (
            "output/[method]frame-sink.reserve",
            stringify!(FrameSink::reserve),
        ),
        (
            "output/[method]frame-sink.write-rows",
            stringify!(FrameSink::write_rows),
        ),
        (
            "output/[method]frame-sink.commit",
            stringify!(FrameSink::commit),
        ),
        ("log/log", "host import"),
    ]);
    // Referencing each method pins its existence at compile time.
    let _ = (
        <dyn FormatProvider>::info,
        <dyn FormatProvider>::probe,
        <dyn FormatProvider>::open,
        <dyn Session>::describe,
        <dyn Session>::decode,
        <dyn Session>::list,
        <dyn Session>::read_member,
        <dyn ByteSource>::len,
        <dyn ByteSource>::read_at,
        <dyn FrameSink>::reserve,
        <dyn FrameSink>::write_rows,
        <dyn FrameSink>::commit,
    );
    let resolve = resolve();
    let wit: Vec<String> = resolve
        .interfaces
        .iter()
        .flat_map(|(_, interface)| {
            let owner = interface.name.clone().unwrap();
            interface
                .functions
                .keys()
                .map(move |name| format!("{owner}/{name}"))
        })
        .collect();
    let mut wit = wit;
    wit.sort();
    assert_eq!(wit, mirrors.keys().copied().collect::<Vec<_>>());
}

#[test]
fn resources_are_owned_by_the_interfaces_the_traits_mirror() {
    let resolve = resolve();
    let mut resources: Vec<String> = resolve
        .types
        .iter()
        .filter(|(_, def)| matches!(def.kind, TypeDefKind::Resource))
        .map(|(_, def)| {
            let TypeOwner::Interface(owner) = def.owner else {
                panic!("resource outside an interface")
            };
            format!(
                "{}/{}",
                resolve.interfaces[owner].name.as_deref().unwrap(),
                def.name.as_deref().unwrap()
            )
        })
        .collect();
    resources.sort();
    assert_eq!(
        resources,
        [
            "output/frame-sink",
            "provider/member-byte-source",
            "provider/session",
            "source/byte-source"
        ]
    );
}

#[test]
fn the_sdk_matches_and_open_member_returns_an_owned_child() {
    assert_eq!(WIT, include_str!("../../../sdk/wit/lt-format@1/format.wit"));
    let resolve = resolve();
    let (_, provider) = resolve
        .interfaces
        .iter()
        .find(|(_, interface)| interface.name.as_deref() == Some("provider"))
        .unwrap();
    let open = &provider.functions["[method]session.open-member"];
    let Some(Type::Id(result)) = open.result else {
        panic!("open-member must return a result")
    };
    let TypeDefKind::Result(result) = &resolve.types[result].kind else {
        panic!("open-member must return a result")
    };
    let Some(Type::Id(child)) = result.ok else {
        panic!("open-member must return a child")
    };
    let resource = provider.types["member-byte-source"];
    assert!(
        child == resource
            || matches!(resolve.types[child].kind, TypeDefKind::Handle(Handle::Own(id)) if id == resource)
    );
}
