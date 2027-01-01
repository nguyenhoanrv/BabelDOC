//! The fonts BabelDOC writes translations with.

use anyhow::{Context as _, Result, anyhow};
use babeldoc_pipeline_stages::font_mapper::{
    FontMapper, FontMapperAssetsError, SourceFontStyle, font_mapper_with_source_styles_from_verified_asset_paths,
};
use babeldoc_writer_core::FontMetadata;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

/// Made from `babeldoc/assets/embedding_assets_metadata.py` by `tools/font_table.py`.
const TABLE: &str = include_str!("../fonts.json");

pub struct Fonts {
    pub(crate) mapper: Arc<FontMapper>,
    pub(crate) styles: HashMap<String, SourceFontStyle>,
    pub(crate) metadata: Vec<(String, FontMetadata)>,
}

/// `get_font_family` of BabelDOC.
fn family_name(lang: &str) -> &'static str {
    let lang = lang.to_uppercase();
    let of = |codes: &[&str]| codes.iter().any(|code| lang.contains(code));
    match () {
        () if of(&["KR"]) => "KR",
        () if of(&["JP", "JA"]) => "JP",
        () if of(&["HK"]) => "HK",
        () if of(&["TW"]) => "TW",
        () if of(&["EN"]) => "EN",
        () if of(&["CN"]) => "CN",
        () => "EN",
    }
}

impl Fonts {
    /// BabelDOC's fonts for a language, from the folder it downloads them to.
    pub fn for_language(lang: &str, folder: &Path) -> Result<Self> {
        let table: Value = serde_json::from_str(TABLE)?;
        Self::load(&table["families"][family_name(lang)], &table["fonts"], folder)
    }

    /// `family`: the names of the files for `normal`, `script`, `fallback` and `base`. `known`: what is known about each file, as in
    /// BabelDOC's `EMBEDDING_FONT_METADATA`. A file that is missing or has another `sha3_256` is an error.
    pub fn load(family: &Value, known: &Value, folder: &Path) -> Result<Self> {
        // the order of the groups is that of the font lists in the written PDF
        let mut names: Vec<&str> = Vec::new();
        for group in ["normal", "script", "fallback", "base"] {
            for name in family[group].as_array().with_context(|| format!("the font family has no {group}"))? {
                let name = name.as_str().context("the name of a font is not text")?;
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        let table = |of: &dyn Fn(&str) -> Value| -> Value { names.iter().map(|n| ((*n).to_owned(), of(n))).collect::<serde_json::Map<_, _>>().into() };
        let paths = table(&|name| json!(folder.join(name)));
        let sums = table(&|name| known[name]["sha3_256"].clone());
        let loaded = font_mapper_with_source_styles_from_verified_asset_paths(family, &paths, &sums, None).map_err(|error| match error {
            FontMapperAssetsError::InvalidOrMismatchedAsset(name) => anyhow!("the font file is missing or changed: {name}"),
            FontMapperAssetsError::InvalidInput(message) => anyhow!("{message}"),
            FontMapperAssetsError::Font(error) => anyhow!("{error}"),
        })?;
        let metadata = |name: &str| -> Result<FontMetadata> {
            let font = &known[name];
            let number = |key: &str| font[key].as_f64().with_context(|| format!("{name} has no {key}"));
            Ok(FontMetadata {
                font_name: font["font_name"].as_str().with_context(|| format!("{name} has no font_name"))?.into(),
                ascent: number("ascent")?,
                descent: number("descent")?,
                encoding_length: number("encoding_length")? as i64,
            })
        };
        let mut all = names.iter().map(|name| Ok(((*name).to_owned(), metadata(name)?))).collect::<Result<Vec<_>>>()?;
        let base = family["base"][0].as_str().context("the font family has no base font")?;
        all.push(("base".into(), metadata(base)?));
        Ok(Self { mapper: loaded.mapper, styles: loaded.source_styles.into_iter().collect(), metadata: all })
    }

    #[cfg(feature = "mupdf")]
    pub(crate) fn names(&self) -> impl Iterator<Item = &str> {
        self.metadata.iter().map(|(_, font)| font.font_name.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_family_names_known_fonts() {
        let table: Value = serde_json::from_str(TABLE).unwrap();
        for lang in ["ko-KR", "ja", "zh-HK", "zh-TW", "en", "zh-CN", "vi"] {
            let family = &table["families"][family_name(lang)];
            for group in ["normal", "script", "fallback", "base"] {
                for name in family[group].as_array().unwrap() {
                    assert!(table["fonts"][name.as_str().unwrap()]["sha3_256"].is_string(), "{lang}: {name}");
                }
            }
        }
    }

    #[test]
    fn a_missing_font_file_is_named() {
        let error = Fonts::for_language("vi", Path::new("/nowhere")).err().unwrap().to_string();
        assert!(error.contains(".ttf"), "{error}");
    }
}
