//! Languages: complete translations, choosing one, and messages that follow the choice. In a
//! program of its own, because the language is the same for all threads of a process.
//! `tests/texts.mjs` compares the texts with the places where they are used.

use intl_pluralrules::{PluralCategory, PluralRuleType, PluralRules};
use onesync_core::config::DataDir;
use onesync_core::engine::Engine;
use onesync_core::i18n::{current, languages, resolve, set_language, Long, Text, PSEUDO, SYSTEM};
use onesync_core::model::*;
use onesync_core::session::Goal;
use onesync_core::text;
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use unic_langid::LanguageIdentifier;

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn alone(language: &str) -> MutexGuard<'static, ()> {
    let guard = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    set_language(language);
    guard
}

fn catalogs() -> Vec<(String, Map<String, Value>)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../locales");
    let mut all: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .map(|p| {
            let text = fs::read_to_string(&p).unwrap();
            let entries = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
            (p.file_stem().unwrap().to_str().unwrap().to_string(), entries)
        })
        .collect();
    all.sort_by_key(|(code, _)| code.clone());
    all
}

/// Whether a file such as `de-AT.json` only contains what differs from `de.json`.
fn regional(code: &str, all: &[(String, Map<String, Value>)]) -> bool {
    code.split_once('-').is_some_and(|(general, _)| all.iter().any(|(c, _)| c == general))
}

/// The names in `{ }`.
fn placeholders(s: &str) -> BTreeSet<String> {
    s.split('{').skip(1).filter_map(|x| x.split_once('}')).map(|(name, _)| name.to_string()).collect()
}

fn forms(v: &Value) -> Vec<(&str, &str)> {
    match v {
        Value::String(s) => vec![("other", s)],
        Value::Object(o) => o.iter().map(|(k, v)| (k.as_str(), v.as_str().unwrap_or_default())).collect(),
        _ => vec![],
    }
}

/// The plural forms that a language needs for the numbers that occur in practice.
fn needed_forms(code: &str) -> BTreeSet<&'static str> {
    let rules = [code, code.split('-').next().unwrap()]
        .into_iter()
        .find_map(|c| PluralRules::create(c.parse::<LanguageIdentifier>().unwrap(), PluralRuleType::CARDINAL).ok())
        .unwrap();
    (0..=200usize)
        .map(|n| match rules.select(n).unwrap() {
            PluralCategory::ZERO => "zero",
            PluralCategory::ONE => "one",
            PluralCategory::TWO => "two",
            PluralCategory::FEW => "few",
            PluralCategory::MANY => "many",
            PluralCategory::OTHER => "other",
        })
        .chain(["other"])
        .collect()
}

#[test]
fn every_translation_is_complete_and_has_the_same_values() {
    let all = catalogs();
    let english = &all.iter().find(|(c, _)| c == "en").unwrap().1;
    let mut wrong = vec![];
    for (code, entries) in &all {
        let needed = needed_forms(code);
        for key in english.keys().filter(|k| !regional(code, &all) && !entries.contains_key(*k)) {
            wrong.push(format!("{code}: {key} is missing"));
        }
        for (key, value) in entries {
            let Some(original) = english.get(key) else {
                wrong.push(format!("{code}: {key} is not an entry of en.json"));
                continue;
            };
            if value.is_object() != original.is_object() {
                wrong.push(format!("{code}: {key} has plural forms in one language only"));
            }
            if value.is_object() {
                let has: BTreeSet<_> = forms(value).iter().map(|(name, _)| *name).collect();
                if has != needed {
                    wrong.push(format!("{code}: {key} has the forms {has:?}, but needs {needed:?}"));
                }
            }
            let wanted = placeholders(forms(original).iter().find(|(f, _)| *f == "other").map_or("", |(_, s)| s));
            for (form, s) in forms(value) {
                // Many languages separate thousands with a space.
                if key == "number.separator" {
                    if s.chars().count() != 1 || s == " " {
                        wrong.push(format!("{code}: {key} is not a single character that keeps the number together"));
                    }
                } else if s.trim().is_empty() || s.trim() != s {
                    wrong.push(format!("{code}: {key} is empty, or begins or ends with a space"));
                }
                let mut has = placeholders(s);
                if form != "other" {
                    // "In the last minute" needs no number.
                    has.extend(wanted.get("n").cloned());
                }
                if has != wanted {
                    wrong.push(format!("{code}: {key} ({form}) has {has:?} instead of {wanted:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert!(all.len() >= 45 && english.len() > 1000, "{} languages, {} entries", all.len(), english.len());
}

#[test]
fn texts_are_translated_and_not_only_copied() {
    let all = catalogs();
    let english = all.iter().find(|(c, _)| c == "en").unwrap().1.clone();
    for (code, entries) in all.iter().filter(|(c, _)| regional(c, &all)) {
        let general = &all.iter().find(|(c, _)| code.starts_with(&format!("{c}-"))).unwrap().1;
        let repeated: Vec<_> = entries.iter().filter(|(k, v)| general.get(*k) == Some(v)).map(|(k, _)| k).collect();
        assert!(repeated.is_empty(), "{code} repeats the general language: {repeated:?}");
    }
    for (code, entries) in all.iter().filter(|(c, _)| !c.starts_with("en")) {
        let same = |k: &str| entries.get(k) == english.get(k);
        // Sentences that are still in English. Single words may be the same, such as "System".
        let copied: Vec<_> = english
            .iter()
            .filter(|(k, v)| same(k) && forms(v).iter().any(|(_, s)| s.split(' ').filter(|w| w.len() > 2 && !w.starts_with('{')).count() > 2))
            .map(|(k, _)| k.as_str())
            .collect();
        assert!(copied.is_empty(), "{code}: {copied:?}");
    }
}

#[test]
fn the_best_language_is_found() {
    for (wanted, found) in [
        ("de", "de"),
        ("DE", "de"),
        ("de-AT", "de-AT"),
        ("de_CH", "de"),
        ("es-419", "es"),
        ("bn-BD", "bn"),
        ("en-GB", "en-GB"),
        ("en-US", "en"),
        ("nb-NO", "nb"),
        ("no", "nb"),
        ("nn-NO", "nn"),
        ("pt", "pt-PT"),
        ("pt-AO", "pt-PT"),
        ("pt-br", "pt-BR"),
        ("sr-Latn-RS", "sr-Latn"),
        ("sr-Cyrl-RS", "sr-Latn"),
        ("uz-Latn-UZ", "uz-Latn"),
        ("uz-Cyrl-UZ", "uz-Cyrl"),
        ("zh-CN", "zh-Hans"),
        ("zh-Hans-SG", "zh-Hans"),
        ("zh-TW", "zh-Hant"),
        ("zh_HK", "zh-Hant"),
        ("zh-Hant-MO", "zh-Hant"),
        ("tlh", "en"),
        ("", "en"),
        ("../../x", "en"),
        (PSEUDO, PSEUDO),
    ] {
        assert_eq!(resolve(wanted), found, "{wanted}");
    }
    // Whatever this computer uses, there is a language for it.
    assert!(languages().iter().any(|(c, ..)| *c == resolve(SYSTEM)));
}

#[test]
fn languages_are_offered_under_their_own_names() {
    let _alone = alone("de");
    let all = languages();
    for wanted in [("bn", "বাংলা", "Bengali"), ("de", "Deutsch", "German"), ("en", "English", "English"), ("es", "Español", "Spanish")] {
        assert!(all.contains(&wanted), "{all:?}");
    }
    assert!(!all.iter().any(|(c, ..)| *c == PSEUDO), "the language for tests is not offered");
    let own: BTreeSet<_> = all.iter().map(|(_, name, _)| *name).collect();
    assert_eq!(own.len(), all.len(), "two languages have the same name");
}

/// The languages of Allway Sync under the same names and in the same order, and Bengali.
#[test]
fn the_menu_has_every_language() {
    let wanted = "Arabic, Armenian, Bengali, Bulgarian, Chinese (Simplified), Chinese (Traditional), Croatian, Czech, Danish, \
        Dutch, English, English - United Kingdom, Estonian, Finnish, French, German, German - Austria, Greek - Greece, Hebrew, \
        Hungarian, Indonesian, Italian, Japanese, Korean, Latvian, Lithuanian, Macedonian, Norwegian, \
        Norwegian (Nynorsk) - Norway, Polish, Portuguese, Portuguese - Brazil, Romanian, Russian, Serbian (Latin) - Serbia, \
        Slovak, Slovenian, Spanish, Swedish - Sweden, Thai, Turkish, Ukrainian - Ukraine, Uzbek (Cyrillic) - Uzbekistan, \
        Uzbek (Latin) - Uzbekistan, Vietnamese";
    let names: Vec<_> = languages().into_iter().map(|(_, _, english)| english).collect();
    assert_eq!(names, wanted.split(", ").collect::<Vec<_>>());
}

#[test]
fn a_region_only_says_what_is_different() {
    let _alone = alone("en-GB");
    assert_eq!(text!("serve.left", address = "x").to_string(), "x has left", "from the general language");
    assert_eq!(text!("menu.sync_all").to_string(), "Synchronise all");
    set_language("de-AT");
    assert_eq!(text!("run.no_error").to_string(), "Kein Fehler", "not in English");
}

#[test]
fn some_languages_are_written_from_right_to_left() {
    let _alone = alone("en");
    for (code, ..) in languages() {
        set_language(code);
        assert_eq!(current().right_to_left, ["ar", "he"].contains(&code), "{code}");
    }
}

#[test]
fn singular_plural_and_values() {
    let _alone = alone("en");
    let problems = |n: u32| text!("run.problems", n = n).to_string();
    assert_eq!((problems(1), problems(2)), ("Finished with 1 problem".into(), "Finished with 2 problems".into()));
    set_language("de");
    assert_eq!((problems(1), problems(0)), ("Mit 1 Problem abgeschlossen".into(), "Mit 0 Problemen abgeschlossen".into()));
    set_language("bn");
    assert_eq!(problems(5), "5টি সমস্যাসহ শেষ হয়েছে");
    // Values keep their characters, even if they look like placeholders.
    let odd = r"D:\{n}\{path}\ünï ছবি 文件";
    assert!(text!("error.access_denied", path = odd).to_string().ends_with(odd));
    // A text inside another one is translated too.
    let nested = text!("error.warning", text = text!("warning.deletion", n = 3u32));
    set_language("es");
    assert_eq!(nested.to_string(), "Detenida por una advertencia: Se eliminarán 3 elementos.");
}

#[test]
fn long_numbers_are_grouped() {
    let _alone = alone("en");
    let shown = |n: u64| text!("log.finished_result", summary = Long(n), result = "").to_string();
    for (n, words) in [(0, "0"), (999, "999"), (1000, "1,000"), (171_327_454_436, "171,327,454,436")] {
        assert_eq!(shown(n), format!("{words} Result: "));
    }
    set_language("de");
    assert_eq!(shown(15_764_402_617), "15.764.402.617 Ergebnis: ");
}

#[test]
fn unknown_entries_never_leave_a_gap() {
    let _alone = alone("de");
    assert_eq!(Text::key("no.such.entry").to_string(), "no.such.entry");
    // Every entry arrives in the interface, in this language or in English.
    let english = catalogs().into_iter().find(|(c, _)| c == "en").unwrap().1;
    let c = current();
    let entries = c.entries();
    assert!(english.keys().all(|k| entries.contains_key(k.as_str())));
}

#[test]
fn the_language_for_tests_marks_and_lengthens() {
    let _alone = alone(PSEUDO);
    let s = text!("error.no_job", name = "x").to_string();
    assert!(s.starts_with('⟦') && s.ends_with("~⟧") && s.contains("\"x\""), "{s}");
    assert!(s.chars().count() as f64 > "There is no job named \"x\"".len() as f64 * 1.3);
}

#[test]
fn stored_texts_stay_translatable() {
    let _alone = alone("en");
    let text = text!("error.needs_decision", text = text!("warning.changed_twice", n = 2u32));
    let stored = text.store();
    set_language("de");
    assert_eq!(Text::restore(&stored), text);
    assert!(Text::restore(&stored).to_string().starts_with("Gestoppt, weil eine Entscheidung nötig ist: 2 Dateien"));
    // Names and messages of Windows are stored as they are, as in earlier versions.
    assert_eq!(Text::restore("Old words"), Text::from("Old words"));
    // An entry that a later version no longer has: the words of that time.
    let gone = stored.replace("error.needs_decision", "error.gone");
    assert!(Text::restore(&gone).to_string().starts_with("Stopped because this needs a decision"));
}

struct Rig {
    // The engine lets go of its files before the folder is removed.
    eng: Arc<Engine>,
    tmp: tempfile::TempDir,
}

impl Rig {
    fn data(&self) -> PathBuf {
        self.tmp.path().join("data")
    }

    fn new(settings: &str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let dir = DataDir::locate(Some(tmp.path().join("data"))).unwrap();
        fs::write(dir.settings(), settings).unwrap();
        Rig { eng: Engine::open(dir, false, Box::new(|_| {})).unwrap(), tmp }
    }

    fn reopen(self) -> Self {
        let Rig { eng, tmp } = self;
        drop(eng);
        let dir = DataDir::locate(Some(tmp.path().join("data"))).unwrap();
        Rig { eng: Engine::open(dir, false, Box::new(|_| {})).unwrap(), tmp }
    }

    fn choose(&self, language: &str) {
        self.eng.update(|p| { p.settings.language = language.into(); Ok(()) }).unwrap();
    }

    fn log(&self) -> String {
        self.eng.log.since(0).into_iter().map(|l| l.text + "\n").collect()
    }
}

#[test]
fn everything_follows_the_choice_and_keeps_it() {
    let _alone = alone("en");
    let rig = Rig::new(r#"{"settings":{"language":"en"}}"#);
    let mut job = Job { name: "Fotos ছবি".into(), roots: vec![], ..Default::default() };
    for name in ["a", "b"] {
        let p = rig.tmp.path().join(name);
        fs::create_dir(&p).unwrap();
        fs::write(p.join(format!("{name}.txt")), name).unwrap();
        let location = Location::Folder { path: p.to_string_lossy().into(), login: String::new(), password: String::new() };
        job.roots.push(Root { location, ..Default::default() });
    }
    let id = job.id.clone();
    rig.eng.save_job(job).unwrap();
    assert!(rig.eng.start(&id, Goal::Synchronize, false).unwrap().join().unwrap());
    let summary = |rig: &Rig| rig.eng.history(None).unwrap()[0].summary.to_string();
    assert!(rig.log().contains("Synchronizing started, job: \"Fotos ছবি\""), "{}", rig.log());
    assert_eq!(summary(&rig), "Finished successfully");

    // At once, for what was said before as well.
    rig.choose("de");
    assert!(rig.log().contains("Synchronisierung gestartet, Auftrag: „Fotos ছবি“") && !rig.log().contains("started"), "{}", rig.log());
    assert_eq!(summary(&rig), "Erfolgreich abgeschlossen");
    let e = rig.eng.find_jobs(&["Nope".into()]).unwrap_err();
    assert_eq!(e.to_string(), "Es gibt keinen Auftrag mit dem Namen „Nope“");
    let status = &rig.eng.statistics().unwrap()[0].0;
    assert!(status.to_string().contains("Tag"), "{status}");

    // After a restart.
    set_language("en");
    let rig = rig.reopen();
    assert_eq!(rig.eng.profile().settings.language, "de");
    assert_eq!((current().code.as_str(), summary(&rig).as_str()), ("de", "Erfolgreich abgeschlossen"));
    // The command line reads the same setting before anything else is opened.
    assert_eq!(DataDir::language(Some(rig.data())), "de");
    // The database keeps the words of the time when they were written.
    assert!(rig.eng.start(&id, Goal::Synchronize, false).unwrap().join().unwrap());
    let file = rig.tmp.path().join("log.txt");
    assert!(rig.eng.log.export(&file).unwrap());
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains("Synchronizing started") && text.contains("Synchronisierung gestartet"), "{text}");
}

#[test]
fn settings_without_or_with_an_unknown_language() {
    let _alone = alone("en");
    set_language("de");
    // As written before there were languages: English, whatever Windows uses.
    let rig = Rig::new(r#"{"settings":{"theme":"dark"}}"#);
    let s = rig.eng.profile().settings;
    assert_eq!((s.language.as_str(), s.theme), ("en", Theme::Dark));
    assert_eq!(current().code, "en");
    assert_eq!(DataDir::language(Some(rig.data().join("none"))), "en", "at the very first start");
    // Who wants the language of Windows can still choose it.
    rig.choose(SYSTEM);
    assert_eq!((rig.reopen().eng.profile().settings.language.as_str(), current().code.as_str()), (SYSTEM, resolve(SYSTEM).as_str()));
    // Perhaps from a later version: English now, and the setting is kept.
    let rig = Rig::new(r#"{"settings":{"language":"xx-new"}}"#);
    assert_eq!(current().code, "en");
    rig.eng.update(|p| { p.settings.log_items = 300; Ok(()) }).unwrap();
    let rig = rig.reopen();
    assert_eq!((rig.eng.profile().settings.language.as_str(), rig.eng.profile().settings.log_items), ("xx-new", 300));
}

#[test]
fn every_setting_survives_a_restart() {
    let _alone = alone("en");
    let rig = Rig::new("{}");
    // Every value differs from the default, so that a forgotten one is noticed.
    let mut changed = serde_json::to_value(rig.eng.profile().settings).unwrap();
    fn change(v: &mut Value) {
        match v {
            Value::Bool(b) => *b = !*b,
            Value::Number(n) => *v = (n.as_u64().unwrap() + 7).into(),
            Value::Object(o) => o.values_mut().for_each(change),
            Value::String(s) if s.is_empty() => *s = "echo ছবি".into(),
            _ => {}
        }
    }
    change(&mut changed);
    changed["language"] = "bn".into();
    changed["theme"] = "dark".into();
    changed["log_level"] = "error".into();
    let default = serde_json::to_value(rig.eng.profile().settings).unwrap();
    for (k, v) in changed.as_object().unwrap() {
        assert_ne!(Some(v), default.get(k), "{k} was not changed");
    }
    let settings: AppSettings = serde_json::from_value(changed.clone()).unwrap();
    rig.eng.update(|p| { p.settings = settings; Ok(()) }).unwrap();
    let rig = rig.reopen();
    assert_eq!(serde_json::to_value(rig.eng.profile().settings).unwrap(), changed);
    assert_eq!(current().code, "bn");
}
