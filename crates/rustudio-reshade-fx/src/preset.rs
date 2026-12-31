//! ReShade presets: an `.ini` with the techniques that are on, their order,
//! preprocessor definitions and a section of uniform values per effect.
//!
//! Keys and sections rustudio doesn't use are kept, so a preset can go back
//! to ReShade.

use crate::module::Type;

type Key = (String, Vec<String>);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Preset {
    /// The unnamed section first, then one per effect file.
    sections: Vec<(String, Vec<Key>)>,
}

impl Preset {
    pub fn parse(text: &str) -> Preset {
        let mut p = Preset::default();
        let mut section = String::new();
        for line in text.trim_start_matches('\u{feff}').lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with([';', '/', '#']) {
                continue;
            }
            if let Some(rest) = line.strip_prefix('[') {
                section = rest.split(']').next().unwrap_or_default().trim().to_owned();
                continue;
            }
            let (key, value) = line.split_once('=').unwrap_or((line, ""));
            let mut elements = Vec::new();
            if !value.trim().is_empty() {
                let mut element = String::new();
                let mut chars = value.trim().chars().peekable();
                while let Some(c) = chars.next() {
                    if c != ',' {
                        element.push(c);
                    } else if chars.next_if_eq(&',').is_some() {
                        element.push(',');
                    } else {
                        elements.push(std::mem::take(&mut element));
                    }
                }
                elements.push(element);
            }
            p.key(&section, key.trim()).extend(elements);
        }
        p
    }

    fn key(&mut self, section: &str, name: &str) -> &mut Vec<String> {
        let s = match self.sections.iter().position(|s| s.0 == section) {
            Some(i) => i,
            None => {
                // (the unnamed section has to come first)
                let at = if section.is_empty() { 0 } else { self.sections.len() };
                self.sections.insert(at, (section.to_owned(), Vec::new()));
                at
            }
        };
        let keys = &mut self.sections[s].1;
        let k = keys.iter().position(|k| k.0 == name).unwrap_or_else(|| {
            keys.push((name.to_owned(), Vec::new()));
            keys.len() - 1
        });
        &mut keys[k].1
    }

    /// The elements of a key; the unnamed section is `""`.
    pub fn get(&self, section: &str, name: &str) -> Option<&[String]> {
        let keys = &self.sections.iter().find(|s| s.0 == section)?.1;
        keys.iter().find(|k| k.0 == name).map(|k| k.1.as_slice())
    }

    pub fn set(&mut self, section: &str, name: &str, elements: Vec<String>) {
        *self.key(section, name) = elements;
    }

    pub fn remove(&mut self, section: &str, name: &str) {
        if let Some(s) = self.sections.iter_mut().find(|s| s.0 == section) {
            s.1.retain(|k| k.0 != name);
        }
    }

    /// Older presets only name a technique, so any file may provide it.
    pub fn uses_file(&self, file: &str) -> bool {
        self.get("", "Techniques").unwrap_or_default().iter()
            .any(|t| t.split_once('@').map_or(!t.is_empty(), |(_, f)| f == file))
    }

    /// Whether a technique is on, by `Name@File.fx` or (older presets) its
    /// name alone.
    pub fn is_enabled(&self, technique: &str, file: &str) -> bool {
        Self::position(self.get("", "Techniques").unwrap_or_default(), technique, file).is_some()
    }

    fn position(list: &[String], technique: &str, file: &str) -> Option<usize> {
        let exact = |t: &String| t.split_once('@').is_some_and(|(n, f)| n == technique && f == file);
        list.iter().position(exact).or_else(|| list.iter().position(|t| t == technique))
    }

    /// Whether a technique is listed at all, on or off.
    pub fn knows(&self, technique: &str, file: &str) -> bool {
        Self::position(self.get("", "TechniqueSorting").unwrap_or_default(), technique, file).is_some()
    }

    /// Where a technique comes in the order; None goes after the rest.
    pub fn order(&self, technique: &str, file: &str) -> Option<usize> {
        let sorting = self.get("", "TechniqueSorting").filter(|s| !s.is_empty());
        Self::position(sorting.or(self.get("", "Techniques"))?, technique, file)
    }

    /// Every technique in order (name, file, on).
    pub fn set_techniques(&mut self, all: &[(String, String, bool)]) {
        let name = |t: &(String, String, bool)| format!("{}@{}", t.0, t.1);
        self.set("", "Techniques", all.iter().filter(|t| t.2).map(name).collect());
        self.set("", "TechniqueSorting", all.iter().map(name).collect());
    }

    /// Preprocessor definitions: `""` for all effects or an effect's file.
    pub fn definitions(&self, file: &str) -> Vec<(String, String)> {
        let list = self.get(file, "PreprocessorDefinitions").unwrap_or_default();
        list.iter()
            .filter(|d| !d.is_empty())
            .map(|d| d.split_once('=').unwrap_or((d, "1")))
            .map(|(n, v)| (n.trim().to_owned(), if v.is_empty() { "1".to_owned() } else { v.trim().to_owned() }))
            .collect()
    }

    pub fn set_definitions(&mut self, file: &str, definitions: &[(String, String)]) {
        if definitions.is_empty() {
            self.remove(file, "PreprocessorDefinitions");
        } else {
            let list = definitions.iter().map(|(n, v)| format!("{n}={v}")).collect();
            self.set(file, "PreprocessorDefinitions", list);
        }
    }

    /// A uniform's saved components, as the bits of its type. A component
    /// that isn't a number is None.
    pub fn uniform(&self, file: &str, name: &str, ty: &Type) -> Option<Vec<Option<u32>>> {
        let list = self.get(file, name)?;
        let one = |s: &String| -> Option<u32> {
            let s = s.trim();
            if ty.is_floating() {
                return s.parse::<f32>().ok().filter(|v| v.is_finite()).map(f32::to_bits);
            }
            match s {
                "true" => Some(1),
                "false" => Some(0),
                _ => s.parse::<i64>().ok().map(|v| v as u32).or_else(|| s.parse::<f32>().ok().map(|v| v as i32 as u32)),
            }
        };
        Some(list.iter().take(ty.components()).map(one).collect())
    }

    pub fn set_uniform(&mut self, file: &str, name: &str, ty: &Type, bits: &[u32]) {
        let one = |v: &u32| {
            if ty.is_floating() {
                format!("{:.6}", f32::from_bits(*v))
            } else if ty.base == crate::module::Base::Int || ty.base == crate::module::Base::Min16Int {
                (*v as i32).to_string()
            } else {
                v.to_string()
            }
        };
        self.set(file, name, bits.iter().take(ty.components()).map(one).collect());
    }
}

impl std::fmt::Display for Preset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (i, (name, keys)) in self.sections.iter().enumerate() {
            if i > 0 {
                writeln!(f)?;
            }
            if !name.is_empty() {
                writeln!(f, "[{name}]")?;
            }
            for (key, elements) in keys {
                let list: Vec<String> = elements.iter().map(|e| e.replace(',', ",,")).collect();
                writeln!(f, "{key}={}", list.join(","))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::Base;

    const TEXT: &str = "PreprocessorDefinitions=A=1,B=float2(1,,2),C\n\
        Techniques=Deband@Deband.fx,Old\n\
        TechniqueSorting=LUT@LUT.fx,Deband@Deband.fx,Old\n\
        KeyDeband@Deband.fx=112,0,0,0\n\n\
        [Deband.fx]\nRange=24.500000\nDebug=1\n\n[Unknown.fx]\nThing=1,2,3\n";

    #[test]
    fn a_preset_goes_through_unchanged() {
        assert_eq!(Preset::parse(TEXT).to_string(), TEXT);
        // (with a byte order mark, CRLF, comments and spaces)
        let messy = "\u{feff}; made by hand\r\n Techniques = A@A.fx , B \r\n[ A.fx ]\r\nX=1\r\n";
        assert_eq!(Preset::parse(messy).to_string(), "Techniques=A@A.fx , B\n\n[A.fx]\nX=1\n");
    }

    #[test]
    fn techniques_match_by_file_or_by_name_alone() {
        let p = Preset::parse(TEXT);
        assert!(p.is_enabled("Deband", "Deband.fx"));
        assert!(!p.is_enabled("Deband", "Other.fx"));
        assert!(p.is_enabled("Old", "Any.fx"));
        assert!(!p.is_enabled("LUT", "LUT.fx"));
        assert!(p.order("LUT", "LUT.fx") < p.order("Deband", "Deband.fx"));
        assert_eq!(p.order("New", "New.fx"), None);
    }

    #[test]
    fn definitions_keep_commas_and_default_to_one() {
        let mut p = Preset::parse(TEXT);
        let want = [("A", "1"), ("B", "float2(1,2)"), ("C", "1")].map(|(n, v)| (n.to_owned(), v.to_owned()));
        assert_eq!(p.definitions(""), want);
        p.set_definitions("Deband.fx", &want);
        assert_eq!(Preset::parse(&p.to_string()).definitions("Deband.fx"), want);
    }

    #[test]
    fn uniform_values_read_back() {
        let mut p = Preset::parse(TEXT);
        let float3 = Type::new(Base::Float, 3, 1);
        let bits = [0.25f32, -1.0, 1e-3].map(f32::to_bits);
        p.set_uniform("Deband.fx", "Tint", &float3, &bits);
        assert_eq!(p.uniform("Deband.fx", "Tint", &float3), Some(bits.map(Some).to_vec()));
        let int = Type::new(Base::Int, 1, 1);
        p.set_uniform("Deband.fx", "N", &int, &[-3i32 as u32]);
        assert_eq!(p.uniform("Deband.fx", "N", &int), Some(vec![Some(-3i32 as u32)]));
        p.set("Deband.fx", "N", vec!["nan".into()]);
        assert_eq!(p.uniform("Deband.fx", "N", &Type::new(Base::Float, 1, 1)), Some(vec![None]));
        assert_eq!(p.uniform("Deband.fx", "Missing", &int), None);
    }
}
