//! The model's type names as Rust types.

use crate::model::{Kind, Model, Result};

/// A parsed type name: `OcaMap<OcaID16,OcaSignalPath>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Type {
    pub name: String,
    pub arguments: Vec<Type>,
}

/// Which traits a type can derive.
#[derive(Debug, Clone, Copy)]
pub struct Traits {
    pub copy: bool,
    /// False where there is a float in it.
    pub total: bool,
}

impl Type {
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        let Some((name, rest)) = text.split_once('<') else {
            return if text.is_empty() {
                Err("empty type name".into())
            } else {
                Ok(Self {
                    name: text.into(),
                    arguments: Vec::new(),
                })
            };
        };
        let inner = rest
            .strip_suffix('>')
            .ok_or_else(|| format!("unbalanced type {text}"))?;
        let (mut arguments, mut depth, mut start) = (Vec::new(), 0, 0);
        for (index, character) in inner.char_indices() {
            match character {
                '<' => depth += 1,
                '>' => depth -= 1,
                ',' if depth == 0 => {
                    arguments.push(Self::parse(&inner[start..index])?);
                    start = index + 1;
                }
                _ => {}
            }
        }
        arguments.push(Self::parse(&inner[start..])?);
        Ok(Self {
            name: name.trim().into(),
            arguments,
        })
    }

    /// The type with its aliases replaced by what they stand for.
    pub fn resolved(&self, model: &Model) -> Result<Self> {
        if let Some(Kind::Typedef(base)) = model.datatypes.get(&self.name).map(|d| &d.kind) {
            return Self::parse(base)?.resolved(model);
        }
        let arguments = self
            .arguments
            .iter()
            .map(|a| a.resolved(model))
            .collect::<Result<_>>()?;
        Ok(Self {
            name: self.name.clone(),
            arguments,
        })
    }

    pub fn is_number(&self) -> bool {
        let digits = |prefix| {
            self.name
                .strip_prefix(prefix)
                .is_some_and(|n: &str| n.parse::<u8>().is_ok())
        };
        ["OcaInt", "OcaUint", "OcaFloat"].into_iter().any(digits)
    }

    pub fn rust(&self) -> Result<String> {
        let arguments = self
            .arguments
            .iter()
            .map(Self::rust)
            .collect::<Result<Vec<_>>>()?;
        Ok(match (self.name.as_str(), arguments.as_slice()) {
            ("OcaBoolean", []) => "bool".into(),
            ("OcaString", []) => "String".into(),
            ("OcaBlob", []) => "Vec<u8>".into(),
            ("OcaLongBlob" | "OcaBitstring" | "OcaClassID", []) => self.name[3..].into(),
            ("OcaBlobFixedLen", [n]) => format!("[u8; {n}]"),
            ("OcaArray1D", [item, n]) => format!("[{item}; {n}]"),
            ("OcaList", [item]) => format!("Vec<{item}>"),
            ("OcaArray2D" | "OcaList2D", [item]) => format!("Array2D<{item}>"),
            ("OcaList32", [item]) => format!("List32<{item}>"),
            ("OcaMap", [key, value]) => format!("BTreeMap<{key}, {value}>"),
            ("OcaMultiMap", [key, value]) => format!("Vec<({key}, {value})>"),
            ("OcaVariant", [first, second]) => format!("Variant<{first}, {second}>"),
            ("DT", []) => "T".into(),
            // the library has a `Property` of its own
            ("OcaProperty", []) => "crate::types::Property".into(),
            (number, []) if number.parse::<usize>().is_ok() => number.into(),
            (name, []) if self.is_number() => name[3..]
                .replace("Uint", "u")
                .replace("Int", "i")
                .replace("Float", "f"),
            (name, []) => type_name(name)?,
            (name, arguments) => format!("{}<{}>", type_name(name)?, arguments.join(", ")),
        })
    }

    pub fn traits(&self, model: &Model) -> Result<Traits> {
        let resolved = self.resolved(model)?;
        let mut traits = Traits {
            copy: true,
            total: true,
        };
        for argument in &resolved.arguments {
            if argument.name.parse::<usize>().is_err() {
                let inner = argument.traits(model)?;
                traits = Traits {
                    copy: traits.copy && inner.copy,
                    total: traits.total && inner.total,
                };
            }
        }
        match resolved.name.as_str() {
            "OcaString" | "OcaBlob" | "OcaLongBlob" | "OcaBitstring" | "OcaClassID" | "OcaList"
            | "OcaList32" | "OcaArray2D" | "OcaList2D" | "OcaMap" | "OcaMultiMap" => {
                traits.copy = false;
            }
            "OcaFloat32" | "OcaFloat64" => traits.total = false,
            name => {
                if let Some(Kind::Struct(fields)) = model.datatypes.get(name).map(|d| &d.kind) {
                    for field in fields {
                        let inner = Self::parse(&field.ty)?.traits(model)?;
                        traits = Traits {
                            copy: traits.copy && inner.copy,
                            total: traits.total && inner.total,
                        };
                    }
                }
            }
        }
        // the library's own types for these have no order
        if matches!(
            resolved.name.as_str(),
            "OcaLongBlob" | "OcaBitstring" | "OcaList32" | "OcaArray2D" | "OcaList2D"
        ) {
            traits.total = false;
        }
        Ok(traits)
    }

    /// Every datatype named in it.
    pub fn names(&self) -> Vec<&str> {
        let mut names = vec![self.name.as_str()];
        names.extend(self.arguments.iter().flat_map(Self::names));
        names
    }
}

/// `OcaMuteState` as `MuteState`.
pub fn type_name(name: &str) -> Result<String> {
    let stripped = name
        .strip_prefix("Oca")
        .ok_or_else(|| format!("unknown type {name}"))?;
    Ok(stripped.replace('_', ""))
}

/// `IDInternal` as `id_internal`, `EmitterONo` as `emitter_ono`.
pub fn snake_case(name: &str) -> String {
    let characters: Vec<char> = name
        .replace("ONos", "Onos")
        .replace("ONo", "Ono")
        .chars()
        .filter(|c| *c != ' ')
        .collect();
    let mut snake = String::new();
    for (index, character) in characters.iter().enumerate() {
        let before = index.checked_sub(1).map(|i| characters[i]);
        let after = characters.get(index + 1);
        let starts_word = character.is_uppercase()
            && before.is_some_and(|b| {
                b.is_lowercase()
                    || b.is_ascii_digit()
                    || (b.is_uppercase() && after.is_some_and(|a| a.is_lowercase()))
            });
        if starts_word {
            snake.push('_');
        }
        snake.extend(character.to_lowercase());
    }
    // "IDs" is one word
    let snake = snake.replace("_i_ds", "_ids").trim_matches('_').to_owned();
    match snake.as_str() {
        "type" | "ref" | "match" | "move" | "loop" => snake + "_",
        _ => snake,
    }
}
