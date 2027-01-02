// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use renku_kit::{
    detect_system_locale, format_localized_single_pass, read_bounded_file_nofollow,
};
use std::collections::HashMap;
use std::path::PathBuf;

pub const APP_SIGNATURE: &str = "application/x-vnd.RenkuOS-AirPrint";

const MAX_CATALOG_BYTES: usize = 256 * 1024;

const EMBEDDED_EN: &str = include_str!("../data/catalogs/en.catkeys");
const EMBEDDED_FR: &str = include_str!("../data/catalogs/fr.catkeys");
const EMBEDDED_DE: &str = include_str!("../data/catalogs/de.catkeys");
const EMBEDDED_ES: &str = include_str!("../data/catalogs/es.catkeys");
const EMBEDDED_JA: &str = include_str!("../data/catalogs/ja.catkeys");

#[derive(Debug, Clone, Default)]
pub struct Catalog {
    lang: String,
    entries: HashMap<String, String>,
}

impl Catalog {
    /// Loads the catalog for `locale` (or detects the system locale via
    /// [`renku_kit::detect_system_locale`], including Haiku's `Locale settings`
    /// HMF1 file). Always starts from the embedded catalog fallback and overlays
    /// any installed `.catkeys` file from `/boot/system/data/locale/catalogs/`.
    pub fn load_for_locale(locale: Option<&str>) -> Self {
        let detected = detect_system_locale(locale);
        let embedded_lang = normalize_lang(&detected);
        let mut catalog = Self::parse_with_lang(embedded_catalog_source(&embedded_lang), &detected);

        let disk_path = PathBuf::from(format!(
            "/boot/system/data/locale/catalogs/{APP_SIGNATURE}/{detected}.catkeys"
        ));
        if let Ok(content) = read_bounded_file_nofollow(&disk_path, MAX_CATALOG_BYTES) {
            let disk = Self::parse(&content);
            catalog.entries.extend(disk.entries);
        }
        catalog
    }

    pub fn parse(content: &str) -> Self {
        Self::parse_with_lang(content, "en")
    }

    fn parse_with_lang(content: &str, lang: &str) -> Self {
        let mut entries = HashMap::new();
        for line in content.lines().skip(1) {
            if line.is_empty() {
                continue;
            }
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() == 4 {
                entries.insert(parts[0].to_string(), parts[3].to_string());
            }
        }
        Self {
            lang: lang.to_string(),
            entries,
        }
    }

    pub fn lang(&self) -> &str {
        if self.lang.is_empty() {
            "en"
        } else {
            &self.lang
        }
    }

    pub fn tr<'a>(&'a self, key: &'a str) -> &'a str {
        self.entries.get(key).map(String::as_str).unwrap_or(key)
    }

    /// Formats a localized template string using single-pass placeholder
    /// substitution ([`renku_kit::format_localized_single_pass`]).
    pub fn tr_fmt(&self, key: &str, pairs: &[(&str, &str)]) -> String {
        format_localized_single_pass(self.tr(key), pairs)
    }
}

fn embedded_catalog_source(lang: &str) -> &'static str {
    match lang {
        "fr" => EMBEDDED_FR,
        "de" => EMBEDDED_DE,
        "es" => EMBEDDED_ES,
        "ja" => EMBEDDED_JA,
        _ => EMBEDDED_EN,
    }
}

pub fn normalize_lang(raw: &str) -> String {
    let base = raw.split(['.', '@', '_', '-']).next().unwrap_or("en");
    match base.to_ascii_lowercase().as_str() {
        "fr" | "de" | "es" | "ja" | "en" => base.to_ascii_lowercase(),
        _ => "en".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn normalizes_posix_and_bcp47_locales() {
        assert_eq!(normalize_lang("fr_FR.UTF-8"), "fr");
        assert_eq!(normalize_lang("fr-FR"), "fr");
        assert_eq!(normalize_lang("de-DE@euro"), "de");
        assert_eq!(normalize_lang("ja_JP"), "ja");
        assert_eq!(normalize_lang("zz_ZZ"), "en");
    }

    #[test]
    fn loads_all_five_embedded_locales_via_detect_system_locale() {
        let cases = [
            ("en_US.UTF-8", "Printers", "Add by IP…", "Completed jobs cleared"),
            ("fr_FR.UTF-8", "Imprimantes", "Ajouter par IP…", "Tâches terminées effacées"),
            ("de-DE", "Drucker", "Per IP hinzufügen…", "Erledigte Aufträge gelöscht"),
            ("es_ES", "Impresoras", "Añadir por IP…", "Trabajos completados eliminados"),
            ("ja_JP.UTF-8", "プリンタ", "IP で追加…", "完了済みジョブを消去しました"),
        ];
        for (locale, printers, add_ip, cleared) in cases {
            let cat = Catalog::load_for_locale(Some(locale));
            assert_eq!(cat.tr("Printers"), printers, "locale={locale}");
            assert_eq!(cat.tr("Add by IP…"), add_ip, "locale={locale}");
            assert_eq!(cat.tr("Completed jobs cleared"), cleared, "locale={locale}");
        }

        // Traversal or unknown locales safely fall back to embedded English
        let fallback = Catalog::load_for_locale(Some("../../etc/passwd"));
        assert_eq!(fallback.lang(), "en");
        assert_eq!(fallback.tr("Printers"), "Printers");
    }

    #[test]
    fn all_embedded_catkeys_have_clean_four_column_format_and_matching_keys() {
        let catalogs = [
            ("en", EMBEDDED_EN),
            ("fr", EMBEDDED_FR),
            ("de", EMBEDDED_DE),
            ("es", EMBEDDED_ES),
            ("ja", EMBEDDED_JA),
        ];

        let mut en_keys = BTreeSet::new();
        for (lang, content) in catalogs {
            let mut lines = content.lines();
            let header = lines.next().expect("catkeys must have header line");
            let header_cols: Vec<&str> = header.split('\t').collect();
            assert_eq!(header_cols.len(), 4, "{lang}.catkeys header must have 4 columns");
            assert_eq!(header_cols[0], "1", "{lang}.catkeys format version must be 1");
            assert_eq!(header_cols[2], APP_SIGNATURE, "{lang}.catkeys signature mismatch");

            let mut keys = BTreeSet::new();
            for (line_idx, line) in lines.enumerate() {
                if line.is_empty() {
                    continue;
                }
                let cols: Vec<&str> = line.split('\t').collect();
                assert_eq!(
                    cols.len(),
                    4,
                    "{lang}.catkeys line {} must have exactly 4 tab-separated columns: {line:?}",
                    line_idx + 2
                );
                assert!(!cols[0].is_empty(), "{lang}.catkeys line {} empty key", line_idx + 2);
                assert_eq!(cols[1], "AirPrint", "{lang}.catkeys line {} context mismatch", line_idx + 2);
                assert!(
                    !cols[2].contains("\\t"),
                    "{lang}.catkeys line {} contains literal \\t in comment column: {line:?}",
                    line_idx + 2
                );
                assert!(!cols[3].is_empty(), "{lang}.catkeys line {} empty translation", line_idx + 2);
                assert!(
                    keys.insert(cols[0].to_string()),
                    "{lang}.catkeys duplicate key {:?}",
                    cols[0]
                );
            }

            if lang == "en" {
                en_keys = keys;
            } else {
                assert_eq!(keys, en_keys, "{lang}.catkeys key set must match en.catkeys");
            }
        }
    }

    #[test]
    fn tr_fmt_uses_single_pass_substitution_without_reexpansion() {
        let fr = Catalog::load_for_locale(Some("fr"));
        let msg = fr.tr_fmt("Added {name}", &[("{name}", "HP {count}")]);
        assert_eq!(msg, "HP {count} ajoutée");

        let multi = fr.tr_fmt("{count} nearby printers found", &[("{count}", "3")]);
        assert_eq!(multi, "3 imprimantes à proximité trouvées");

        let injected = format_localized_single_pass(
            "{a} -> {b}",
            &[("{a}", "{b}"), ("{b}", "real")],
        );
        assert_eq!(injected, "{b} -> real");
    }
}
