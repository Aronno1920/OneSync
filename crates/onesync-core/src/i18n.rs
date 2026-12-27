//! Languages. Every text that a person can see is an entry in `locales/<code>.json`, which the
//! engine, both programs and the interface share.
//!
//! The engine passes texts around as [`Text`]: a key with its values. They are put into words
//! only when they are shown, so messages, the log and the history follow a change of the
//! language as well. English is the fallback for whatever a translation lacks.

use intl_pluralrules::{PluralCategory, PluralRuleType, PluralRules};
use parking_lot::RwLock;
use serde::{Serialize, Serializer};
use serde_json::{json, Map, Value};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, LazyLock};
use unic_langid::LanguageIdentifier;

include!(concat!(env!("OUT_DIR"), "/locales.rs"));

/// Setting that follows the language of the operating system.
pub const SYSTEM: &str = "system";
pub const FALLBACK: &str = "en";
/// Artificial language for tests: longer than English and with marks around every text, which
/// shows both texts that are not translated and places where a longer one does not fit.
pub const PSEUDO: &str = "qps-ploc";

// ---------------------------------------------------------------- texts

#[derive(Debug, Clone, PartialEq)]
pub enum Text {
    /// Names, paths, and messages that come from the operating system.
    Plain(String),
    Entry { key: Cow<'static, str>, values: Vec<(Cow<'static, str>, Arg)> },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Arg {
    Number(u64),
    /// A number that may be long, shown as `15,764,402,617`.
    Long(u64),
    Text(Text),
}

/// A text by its key: `text!("log.copying", path = rel)`. The number named `n` selects between
/// singular and plural.
#[macro_export]
macro_rules! text {
    ($key:literal $(, $name:ident = $value:expr)* $(,)?) => {
        $crate::i18n::Text::Entry {
            key: std::borrow::Cow::Borrowed($key),
            values: vec![$((std::borrow::Cow::Borrowed(stringify!($name)), $crate::i18n::Arg::from($value))),*],
        }
    };
}

impl Default for Text {
    fn default() -> Self {
        Text::Plain(String::new())
    }
}

impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Text::Plain(s) => f.write_str(s),
            entry => f.write_str(&current().render(entry)),
        }
    }
}

/// The interface receives finished texts.
impl Serialize for Text {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl From<String> for Text {
    fn from(s: String) -> Self {
        Text::Plain(s)
    }
}
impl From<&str> for Text {
    fn from(s: &str) -> Self {
        Text::Plain(s.into())
    }
}
impl<T: Into<Text>> From<T> for Arg {
    fn from(t: T) -> Self {
        Arg::Text(t.into())
    }
}
macro_rules! number {
    ($($t:ty),*) => { $(impl From<$t> for Arg { fn from(n: $t) -> Self { Arg::Number(n as u64) } })* };
}
number!(u32, u64, usize);

/// Marks a number that may be long: `text!("log.finished", bytes = Long(bytes))`.
pub struct Long(pub u64);

impl From<Long> for Arg {
    fn from(n: Long) -> Self {
        Arg::Long(n.0)
    }
}

/// Marks a stored entry. No path or name can begin like this.
const STORED: char = '\u{1}';

impl Text {
    /// An entry without values.
    pub fn key(key: &'static str) -> Self {
        Text::Entry { key: Cow::Borrowed(key), values: vec![] }
    }

    /// Form for the database, which keeps the text translatable.
    pub fn store(&self) -> String {
        match self {
            Text::Plain(s) => s.clone(),
            // The words of today, in case a later version no longer knows the entry.
            entry => format!("{STORED}{}", json!({ "entry": entry.to_json(), "words": entry.to_string() })),
        }
    }

    pub fn restore(stored: &str) -> Self {
        let Some(data) = stored.strip_prefix(STORED) else { return stored.into() };
        let Ok(v) = serde_json::from_str::<Value>(data) else { return stored.into() };
        Self::from_json(&v["entry"]).unwrap_or_else(|| v["words"].as_str().unwrap_or_default().into())
    }

    fn to_json(&self) -> Value {
        match self {
            Text::Plain(s) => json!(s),
            Text::Entry { key, values } => {
                let values = values.iter().map(|(name, v)| {
                    let v = match v {
                        Arg::Number(n) | Arg::Long(n) => json!(n),
                        Arg::Text(t) => t.to_json(),
                    };
                    (name.to_string(), v)
                });
                json!({ "key": key, "values": values.collect::<Map<_, _>>() })
            }
        }
    }

    fn from_json(v: &Value) -> Option<Self> {
        if let Some(s) = v.as_str() {
            return Some(s.into());
        }
        let key = v["key"].as_str().filter(|k| ENGLISH.strings.contains_key(*k))?;
        let values = v["values"].as_object()?.iter().map(|(name, v)| {
            let v = match v.as_u64() {
                Some(n) => Arg::Number(n),
                None => Arg::Text(Self::from_json(v)?),
            };
            Some((Cow::Owned(name.clone()), v))
        });
        Some(Text::Entry { key: Cow::Owned(key.to_string()), values: values.collect::<Option<_>>()? })
    }
}

// ---------------------------------------------------------------- languages

pub struct Catalog {
    pub code: String,
    rules: PluralRules,
    /// Strings, or objects with one string for each plural form of the language.
    strings: HashMap<String, Value>,
}

static ENGLISH: LazyLock<Catalog> = LazyLock::new(|| Catalog::load(FALLBACK).expect("locales/en.json is unusable"));
static CURRENT: LazyLock<RwLock<Arc<Catalog>>> = LazyLock::new(|| RwLock::new(Arc::new(find(SYSTEM))));

/// Codes and own names of all languages in the program.
pub fn languages() -> Vec<(&'static str, String)> {
    let name = |code| Catalog::load(code).map(|c| c.render(&text!("language.name")));
    FILES.iter().filter_map(|(code, _)| Some((*code, name(code)?))).collect()
}

pub fn current() -> Arc<Catalog> {
    CURRENT.read().clone()
}

/// Use a language from now on. `setting` is a code or [`SYSTEM`].
pub fn set_language(setting: &str) {
    let wanted = resolve(setting);
    if current().code != wanted {
        *CURRENT.write() = Arc::new(find(setting));
    }
}

/// The best language in the program for a setting: `de` for `de-AT`, English for unknown ones.
pub fn resolve(setting: &str) -> String {
    let wanted = if setting == SYSTEM { system_language() } else { setting.to_string() };
    if wanted == PSEUDO {
        return wanted;
    }
    let known = |code: &str| FILES.iter().map(|(c, _)| *c).find(|c| c.eq_ignore_ascii_case(code));
    let wanted = wanted.replace('_', "-");
    let base = wanted.split('-').next().unwrap_or_default();
    known(&wanted).or_else(|| known(base)).unwrap_or(FALLBACK).to_string()
}

fn find(setting: &str) -> Catalog {
    Catalog::load(&resolve(setting)).or_else(|| Catalog::load(FALLBACK)).expect("locales/en.json is unusable")
}

impl Catalog {
    pub fn load(code: &str) -> Option<Self> {
        let source = if code == PSEUDO { FALLBACK } else { code };
        let file = FILES.iter().find(|(c, _)| *c == source)?.1;
        let mut strings: HashMap<String, Value> = serde_json::from_str(file).ok()?;
        if code == PSEUDO {
            strings.values_mut().for_each(exaggerate);
        }
        let rules = PluralRules::create(source.parse::<LanguageIdentifier>().ok()?, PluralRuleType::CARDINAL).ok()?;
        Some(Self { code: code.into(), rules, strings })
    }

    pub fn render(&self, text: &Text) -> String {
        let (key, values) = match text {
            Text::Plain(s) => return s.clone(),
            Text::Entry { key, values } => (key.as_ref(), values),
        };
        let own = self.strings.get(key).and_then(|v| self.form(v, values));
        let Some(pattern) = own.or_else(|| ENGLISH.strings.get(key).and_then(|v| ENGLISH.form(v, values))) else {
            return key.to_string();
        };
        fill(pattern, |name| {
            values.iter().find(|(n, _)| n == name).map(|(_, v)| match v {
                Arg::Number(n) => n.to_string(),
                Arg::Long(n) => in_thousands(*n, &self.render(&text!("number.separator"))),
                Arg::Text(t) => self.render(t),
            })
        })
    }

    /// The right plural form for the number `n`.
    fn form<'a>(&self, entry: &'a Value, values: &[(Cow<str>, Arg)]) -> Option<&'a str> {
        let Value::Object(forms) = entry else { return entry.as_str() };
        let n = values.iter().find_map(|(name, v)| match v {
            Arg::Number(n) if name == "n" => Some(*n as usize),
            _ => None,
        });
        let category = n.and_then(|n| self.rules.select(n).ok()).map_or("other", category_name);
        forms.get(category).or_else(|| forms.get("other"))?.as_str()
    }

    /// All entries for the interface, with English ones where this language has none.
    pub fn entries(&self) -> HashMap<&str, &Value> {
        ENGLISH.strings.iter().chain(&self.strings).map(|(k, v)| (k.as_str(), v)).collect()
    }
}

fn category_name(c: PluralCategory) -> &'static str {
    match c {
        PluralCategory::ZERO => "zero",
        PluralCategory::ONE => "one",
        PluralCategory::TWO => "two",
        PluralCategory::FEW => "few",
        PluralCategory::MANY => "many",
        PluralCategory::OTHER => "other",
    }
}

fn in_thousands(n: u64, separator: &str) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push_str(separator);
        }
        out.push(digit);
    }
    out
}

/// Replace `{name}`. Names without a value stay visible, so that a mistake is noticed.
fn fill(pattern: &str, value: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(pattern.len() + 32);
    let mut rest = pattern;
    while let Some((before, tail)) = rest.split_once('{') {
        out.push_str(before);
        match tail.split_once('}').and_then(|(name, after)| Some((value(name)?, after))) {
            Some((v, after)) => {
                out.push_str(&v);
                rest = after;
            }
            None => {
                out.push('{');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}

fn exaggerate(v: &mut Value) {
    match v {
        Value::String(s) => *s = format!("\u{27e6}{s}{}\u{27e7}", "~".repeat(s.chars().count() * 2 / 5)),
        Value::Object(forms) => forms.values_mut().for_each(exaggerate),
        _ => {}
    }
}

#[cfg(windows)]
fn system_language() -> String {
    use windows_sys::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
    let (mut count, mut len) = (0u32, 512u32);
    let mut buf = [0u16; 512];
    // SAFETY: the buffer has the stated length and all pointers are valid.
    let ok = unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, buf.as_mut_ptr(), &mut len) };
    // Several names, each followed by a zero. The first one is the preferred language.
    let end = buf.iter().position(|c| *c == 0).unwrap_or(0);
    if ok != 0 && end > 0 {
        String::from_utf16_lossy(&buf[..end])
    } else {
        FALLBACK.into()
    }
}

#[cfg(not(windows))]
fn system_language() -> String {
    let set = ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(|v| std::env::var(v).ok().filter(|v| !v.is_empty()));
    set.and_then(|v| v.split(['.', '@']).next().map(String::from)).unwrap_or_else(|| FALLBACK.into())
}
