//! `cargo xtask gen --xmi <path>`: generates the library's datatypes and classes from the
//! AES70-2 class model. The path may be given as `AES70_2_XMI` in the environment instead.

mod emit;
mod model;
mod types;

use model::{Class, Kind, Model, Property, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Overrides {
    class_names: BTreeMap<String, String>,
    typedefs: BTreeMap<String, String>,
    enum_values: BTreeMap<String, BTreeMap<String, i64>>,
    drop_properties: BTreeMap<String, Vec<String>>,
    property_types: BTreeMap<String, BTreeMap<String, String>>,
    initial: BTreeMap<String, BTreeMap<String, String>>,
}

impl Overrides {
    /// Applies those that concern anything in the model, which may be an excerpt.
    fn apply(self, model: &mut Model) -> Result<()> {
        for class in &mut model.classes {
            let id: Vec<String> = class.id.iter().map(u16::to_string).collect();
            if let Some(name) = self.class_names.get(&id.join(".")) {
                class.name.clone_from(name);
            }
            for (name, value) in self.initial.get(&class.name).into_iter().flatten() {
                property(class, name)?.initial = Some(value.clone());
            }
            for (name, ty) in self.property_types.get(&class.name).into_iter().flatten() {
                property(class, name)?.ty.clone_from(ty);
            }
            if let Some(names) = self.drop_properties.get(&class.name) {
                class.properties.retain(|p| !names.contains(&p.name));
            }
        }
        for (name, base) in self.typedefs {
            if let Some(datatype) = model.datatypes.get_mut(&name) {
                datatype.kind = Kind::Typedef(base);
            }
        }
        for (name, values) in self.enum_values {
            if let Some(Kind::Enum { items, .. }) =
                model.datatypes.get_mut(&name).map(|d| &mut d.kind)
            {
                for item in items {
                    item.value = values.get(&item.name).copied().unwrap_or(item.value);
                }
            }
        }
        Ok(())
    }
}

fn property<'a>(class: &'a mut Class, name: &str) -> Result<&'a mut Property> {
    let property = class.properties.iter_mut().find(|p| p.name == name);
    property.ok_or_else(|| format!("{} has no {name}", class.name).into())
}

fn read(path: &Path) -> Result<Model> {
    let mut model =
        Model::read(&std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?)?;
    toml::from_str::<Overrides>(include_str!("../overrides.toml"))?.apply(&mut model)?;
    Ok(model)
}

fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let path = match arguments.as_slice() {
        ["gen", "--xmi", path] => PathBuf::from(path),
        ["gen"] => std::env::var_os("AES70_2_XMI")
            .ok_or("give the model's path as --xmi or AES70_2_XMI")?
            .into(),
        _ => return Err("usage: cargo xtask gen [--xmi <path>]".into()),
    };
    let model = read(&path)?;
    let source = path.file_name().unwrap_or_default().to_string_lossy();
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/ferroca/src/generated");
    for (name, text) in [
        ("types.rs", emit::types(&model, &source)?),
        ("classes.rs", emit::classes(&model, &source)?),
    ] {
        std::fs::write(directory.join(name), text)?;
        // rustfmt leaves the insides of the macros alone, but not the rest
        Command::new("rustfmt")
            .args(["--edition", "2024"])
            .arg(directory.join(name))
            .status()?;
    }
    println!(
        "{} classes, {} datatypes in the model",
        model.classes.len(),
        model.datatypes.len()
    );
    Ok(())
}
