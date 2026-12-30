//! Persistent settings: application options, jobs, filters and policies.
//!
//! Every struct uses `#[serde(default)]` so that settings files written by older
//! versions keep loading when new options are added.

use crate::text;
use serde::{Deserialize, Serialize};

pub fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Profile {
    pub name: String,
    pub settings: AppSettings,
    pub jobs: Vec<Job>,
    pub groups: Vec<Group>,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            name: "Default Profile".into(),
            settings: AppSettings::default(),
            jobs: Vec::new(),
            groups: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppSettings {
    /// Code of the interface language, or `system` for the one of the operating system.
    pub language: String,
    pub theme: Theme,
    pub start_at_logon: bool,
    /// The close button hides the window instead of ending the program.
    pub close_to_tray: bool,
    /// Entry in the context menu of folders in Windows Explorer.
    pub explorer_menu: bool,
    pub notify_success: bool,
    pub notify_failure: bool,
    pub show_root_in_path: bool,
    pub collapse_path: bool,
    pub show_log: bool,
    /// Lines of the event log in the window. The database keeps all of them.
    pub log_items: usize,
    pub log_level: LogLevel,
    pub transfers: Transfers,
    pub actions: CustomActions,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            language: crate::i18n::FALLBACK.into(),
            theme: Theme::System,
            start_at_logon: false,
            close_to_tray: true,
            explorer_menu: false,
            notify_success: false,
            notify_failure: true,
            show_root_in_path: false,
            collapse_path: false,
            show_log: true,
            log_items: 100,
            log_level: LogLevel::Brief,
            transfers: Transfers::default(),
            actions: CustomActions::default(),
        }
    }
}

// ---------------------------------------------------------------- transfers

/// How files are transferred. The defaults leave every decision to OneSync, which knows the
/// disks, the network and the size of each file; see `transfer::select`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Transfers {
    pub way: Way,
    /// Files at the same time, for jobs that have no number of their own. 0 means automatic.
    pub files: usize,
    /// Parts of a large file at the same time. 0 means automatic.
    pub parts: usize,
    /// Size of these parts. 0 means automatic.
    pub part_mb: u64,
    /// Share data between files on the same volume where the file system can do that.
    pub clone: bool,
    pub cache: Cache,
    /// Continue interrupted transfers over a network or to removable drives.
    pub resume: bool,
    pub limit: SpeedLimit,
    /// Jobs at the same time, see `queue`. 0 means automatic.
    pub jobs: usize,
    /// Jobs that use the same disk take turns. Up to version 1.4.0, this was called `queue` and
    /// was on unless somebody switched it off, so what is stored under that name says nothing.
    pub take_turns: bool,
    /// Read files that other programs have locked from a shadow copy, see `shadow`.
    pub shadow: bool,
}

impl Default for Transfers {
    fn default() -> Self {
        Self {
            way: Way::Automatic,
            files: 0,
            parts: 0,
            part_mb: 0,
            clone: true,
            cache: Cache::Automatic,
            resume: true,
            limit: SpeedLimit::default(),
            jobs: 0,
            take_turns: false,
            shadow: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Way {
    Automatic,
    /// The copy function of the operating system.
    System,
    /// Several parts at the same time.
    Parts,
    /// From beginning to end, one block after the other.
    Stream,
}

/// Whether large files pass through the file cache of the operating system.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Cache {
    Automatic,
    Use,
    Around,
}

/// Highest speed of all transfers together.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SpeedLimit {
    pub on: bool,
    pub kb_per_sec: u64,
    /// `None` means always.
    pub hours: Option<Hours>,
}

impl Default for SpeedLimit {
    fn default() -> Self {
        Self { on: false, kb_per_sec: 10 * 1024, hours: None }
    }
}

/// A part of the day. It may go past midnight.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Hours {
    /// Minutes after midnight.
    pub from: u32,
    pub to: u32,
    /// Monday = 0. Empty means every day.
    pub weekdays: Vec<u32>,
}

impl Default for Hours {
    fn default() -> Self {
        Self { from: 8 * 60, to: 18 * 60, weekdays: Vec::new() }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    System,
    Light,
    Dark,
}

/// Least important kind of message that is still logged.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Verbose,
    Brief,
    Warning,
    Error,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CustomActions {
    pub before: String,
    pub after: String,
    pub on_error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Group {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub jobs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Job {
    pub id: String,
    pub name: String,
    pub roots: Vec<Root>,
    /// `None` means all-way; `Some(i)` means one-way from `roots[i]`.
    pub source: Option<usize>,
    pub propagate_deletions: bool,
    pub propagate_modifications: bool,
    pub rules: Rules,
    pub include: Vec<Filter>,
    pub exclude: Vec<Filter>,
    pub versioning: Versioning,
    pub handling: Handling,
    pub automation: Automation,
    pub use_general_actions: bool,
    pub actions: CustomActions,
}

impl Default for Job {
    fn default() -> Self {
        Self {
            id: new_id(),
            name: text!("job.new_name").to_string(),
            roots: vec![Root::default(), Root::default()],
            source: None,
            propagate_deletions: true,
            propagate_modifications: true,
            rules: Rules::default(),
            include: Vec::new(),
            exclude: Vec::new(),
            versioning: Versioning::default(),
            handling: Handling::default(),
            automation: Automation::default(),
            use_general_actions: true,
            actions: CustomActions::default(),
        }
    }
}

impl Job {
    /// Copy with a new identity. Sync state is keyed by ID, so a clone starts fresh.
    pub fn duplicate(&self) -> Job {
        let mut j = self.clone();
        j.id = new_id();
        j.name = text!("job.copy_name", name = self.name.as_str()).to_string();
        for r in &mut j.roots {
            r.id = new_id();
        }
        j
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Root {
    pub id: String,
    pub location: Location,
}

impl Default for Root {
    fn default() -> Self {
        Self { id: new_id(), location: Location::default() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Location {
    /// Local, network (UNC) or mapped-drive folder.
    Folder {
        path: String,
        /// Credentials for a network share; empty to use the current logon.
        #[serde(default)]
        login: String,
        #[serde(default)]
        password: String,
    },
    /// Folder on a removable drive, found by volume serial number whatever its letter.
    Removable { path: String, serial: String, label: String },
    Sftp {
        host: String,
        port: u16,
        path: String,
        login: String,
        #[serde(default)]
        password: String,
        #[serde(default)]
        key_file: String,
        /// SHA-256 fingerprint accepted for the server's host key.
        #[serde(default)]
        host_key: String,
    },
    Ftp {
        host: String,
        port: u16,
        path: String,
        login: String,
        #[serde(default)]
        password: String,
        #[serde(default)]
        encryption: FtpEncryption,
        #[serde(default = "yes")]
        passive: bool,
        #[serde(default)]
        accept_invalid_certs: bool,
    },
    Webdav {
        url: String,
        login: String,
        #[serde(default)]
        password: String,
    },
    S3 {
        endpoint: String,
        region: String,
        bucket: String,
        prefix: String,
        access_key: String,
        #[serde(default)]
        secret_key: String,
        /// `https://host/bucket/key` instead of `https://bucket.host/key`.
        #[serde(default)]
        path_style: bool,
    },
    /// Folder that OneSync offers on another computer.
    Onesync {
        host: String,
        port: u16,
        /// Within the folder that is offered. Empty for all of it.
        #[serde(default)]
        folder: String,
        /// The access code that is shown there.
        #[serde(default)]
        code: String,
    },
}

fn yes() -> bool {
    true
}

impl Default for Location {
    fn default() -> Self {
        Location::Folder { path: String::new(), login: String::new(), password: String::new() }
    }
}

impl Location {
    /// Every field that must be encrypted at rest and removed from exports.
    pub fn secrets_mut(&mut self) -> Vec<&mut String> {
        match self {
            Location::Folder { password, .. }
            | Location::Sftp { password, .. }
            | Location::Ftp { password, .. }
            | Location::Webdav { password, .. } => vec![password],
            Location::S3 { secret_key, .. } => vec![secret_key],
            Location::Onesync { code, .. } => vec![code],
            Location::Removable { .. } => vec![],
        }
    }

    pub fn is_configured(&self) -> bool {
        match self {
            Location::Folder { path, .. } | Location::Removable { path, .. } => {
                !path.trim().is_empty()
            }
            Location::Sftp { host, .. } | Location::Ftp { host, .. } | Location::Onesync { host, .. } => !host.trim().is_empty(),
            Location::Webdav { url, .. } => !url.trim().is_empty(),
            Location::S3 { endpoint, bucket, .. } => {
                !endpoint.trim().is_empty() && !bucket.trim().is_empty()
            }
        }
    }

    /// Human-readable address without credentials.
    pub fn display(&self) -> String {
        match self {
            Location::Folder { path, .. } | Location::Removable { path, .. } => path.clone(),
            Location::Sftp { host, port, path, login, .. } => {
                format!("sftp://{login}@{host}:{port}/{}", path.trim_start_matches('/'))
            }
            Location::Ftp { host, port, path, encryption, .. } => {
                let scheme = if *encryption == FtpEncryption::None { "ftp" } else { "ftps" };
                format!("{scheme}://{host}:{port}/{}", path.trim_start_matches('/'))
            }
            Location::Webdav { url, .. } => url.clone(),
            Location::Onesync { host, port, folder, .. } => format!("onesync://{host}:{port}/{}", folder.trim_start_matches('/')),
            Location::S3 { bucket, prefix, .. } => {
                format!("s3://{bucket}/{}", prefix.trim_start_matches('/'))
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FtpEncryption {
    #[default]
    None,
    Implicit,
    Explicit,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(from = "StoredRules")]
pub struct Rules {
    /// Treat times exactly one hour apart as equal (daylight saving shifts).
    pub ignore_dst: bool,
    /// Copy NTFS permissions between local NTFS folders.
    pub copy_security: bool,
    /// Read every copy back from the disk and compare its checksum with the original.
    pub verify: bool,
    /// Files copied at the same time. 0 means automatic.
    pub files: usize,
}

impl Default for Rules {
    fn default() -> Self {
        Self { ignore_dst: false, copy_security: false, verify: true, files: 0 }
    }
}

/// Rules as they are stored. Until version 1.1, the number of files was called `parallel` and
/// was 4 unless somebody had changed it.
#[derive(Deserialize)]
#[serde(default)]
struct StoredRules {
    ignore_dst: bool,
    copy_security: bool,
    verify: bool,
    files: Option<usize>,
    parallel: usize,
}

impl Default for StoredRules {
    fn default() -> Self {
        let Rules { ignore_dst, copy_security, verify, .. } = Rules::default();
        Self { ignore_dst, copy_security, verify, files: None, parallel: 4 }
    }
}

impl From<StoredRules> for Rules {
    fn from(s: StoredRules) -> Self {
        let files = s.files.unwrap_or(if s.parallel == 4 { 0 } else { s.parallel });
        Self { ignore_dst: s.ignore_dst, copy_security: s.copy_security, verify: s.verify, files }
    }
}

// ---------------------------------------------------------------- filters

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Filter {
    pub pattern: String,
    pub apply_to: ApplyTo,
    pub on_new: bool,
    pub on_changed: bool,
    pub on_deleted: bool,
    pub attributes: AttributeFilter,
    /// Modified within the last N minutes.
    pub modified_within_min: Option<u64>,
    /// Unix seconds.
    pub modified_after: Option<i64>,
    pub modified_before: Option<i64>,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            pattern: "*".into(),
            apply_to: ApplyTo::FilesAndFolders,
            on_new: true,
            on_changed: true,
            on_deleted: true,
            attributes: AttributeFilter::default(),
            modified_within_min: None,
            modified_after: None,
            modified_before: None,
            min_size: None,
            max_size: None,
        }
    }
}

impl Filter {
    pub fn new(pattern: &str, apply_to: ApplyTo) -> Self {
        Self { pattern: pattern.into(), apply_to, ..Default::default() }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ApplyTo {
    FilesAndFolders,
    Files,
    Folders,
    /// Files at any depth, whether or not their folders match a filter.
    FilesInSubfolders,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AttributeFilter {
    pub read_only: Tri,
    pub archive: Tri,
    pub hidden: Tri,
    pub system: Tri,
    pub compressed: Tri,
    pub encrypted: Tri,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Tri {
    #[default]
    Any,
    Set,
    Unset,
}

// ---------------------------------------------------------------- versioning

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Versioning {
    pub deleted: VersionPolicy,
    pub modified: VersionPolicy,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct VersionPolicy {
    pub keep: KeepIn,
    /// Target for `KeepIn::Custom`.
    pub folder: String,
    pub retention: Retention,
}

impl Default for VersionPolicy {
    fn default() -> Self {
        Self { keep: KeepIn::SyncFolder, folder: String::new(), retention: Retention::Days(30) }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum KeepIn {
    /// Old data is removed permanently.
    Nowhere,
    RecycleBin,
    /// Hidden `_ONESYNC\Versioning` folder inside the root.
    SyncFolder,
    Custom,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Retention {
    Forever,
    /// Number of synchronizations.
    Count(u32),
    Days(u32),
}

// ---------------------------------------------------------------- warnings and errors

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum WarningClass {
    Questionable,
    Deletion,
    SubstantialDifference,
    /// Not in Allway Sync: most known files would be deleted, or a folder became empty.
    MassDeletion,
    Other,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    DeviceNotFound,
    Network,
    AccessDenied,
    Other,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OnWarning {
    Stop,
    Alert,
    Ignore,
    Exclude,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OnError {
    Stop,
    Alert,
    Skip,
    AutoRetry,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct PerMode<T> {
    pub manual: T,
    pub auto: T,
}

impl<T: Copy> PerMode<T> {
    pub const fn new(manual: T, auto: T) -> Self {
        Self { manual, auto }
    }
    pub fn get(&self, automatic: bool) -> T {
        if automatic {
            self.auto
        } else {
            self.manual
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Handling {
    pub questionable: PerMode<OnWarning>,
    pub deletion: PerMode<OnWarning>,
    pub substantial_difference: PerMode<OnWarning>,
    pub mass_deletion: PerMode<OnWarning>,
    pub other_warning: PerMode<OnWarning>,
    pub device_not_found: PerMode<OnError>,
    pub network: PerMode<OnError>,
    pub access_denied: PerMode<OnError>,
    pub other_error: PerMode<OnError>,
    /// 0 means unlimited.
    pub retry_count: u32,
    pub retry_delay_sec: u64,
    pub use_locks: bool,
    pub lock_check_sec: u64,
    pub lock_max_sec: u64,
}

impl Default for Handling {
    fn default() -> Self {
        use OnError::*;
        use OnWarning::{Alert as WAlert, Ignore, Stop as WStop};
        Self {
            questionable: PerMode::new(WAlert, Ignore),
            deletion: PerMode::new(Ignore, Ignore),
            substantial_difference: PerMode::new(WAlert, Ignore),
            mass_deletion: PerMode::new(WAlert, WStop),
            other_warning: PerMode::new(WAlert, Ignore),
            device_not_found: PerMode::new(Alert, AutoRetry),
            network: PerMode::new(Alert, AutoRetry),
            access_denied: PerMode::new(Alert, AutoRetry),
            other_error: PerMode::new(Alert, AutoRetry),
            retry_count: 3,
            retry_delay_sec: 60,
            use_locks: false,
            lock_check_sec: 60,
            lock_max_sec: 600,
        }
    }
}

impl Handling {
    pub fn warning(&self, class: WarningClass, automatic: bool) -> OnWarning {
        match class {
            WarningClass::Questionable => self.questionable,
            WarningClass::Deletion => self.deletion,
            WarningClass::SubstantialDifference => self.substantial_difference,
            WarningClass::MassDeletion => self.mass_deletion,
            WarningClass::Other => self.other_warning,
        }
        .get(automatic)
    }
    pub fn error(&self, class: ErrorClass, automatic: bool) -> OnError {
        match class {
            ErrorClass::DeviceNotFound => self.device_not_found,
            ErrorClass::Network => self.network,
            ErrorClass::AccessDenied => self.access_denied,
            ErrorClass::Other => self.other_error,
        }
        .get(automatic)
    }
}

// ---------------------------------------------------------------- automation

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Automation {
    pub on_device: bool,
    /// Minutes between runs.
    pub every_min: Option<u64>,
    /// Minutes without further changes before the job starts. 0 means immediately, which is
    /// after `settle_sec`.
    pub on_change_min: Option<u64>,
    /// Seconds without further changes that bring many changes together into one start.
    pub settle_sec: u64,
    /// Minutes between comparisons that find what the operating system did not report. They
    /// belong to `on_change_min`.
    pub compare_min: Option<u64>,
    /// Minutes without keyboard or mouse input.
    pub on_idle_min: Option<u64>,
    pub on_start: bool,
    pub on_exit: bool,
    pub at_time: Option<AtTime>,
}

impl Default for Automation {
    fn default() -> Self {
        Self {
            on_device: false,
            every_min: None,
            on_change_min: None,
            settle_sec: 2,
            compare_min: Some(60),
            on_idle_min: None,
            on_start: false,
            on_exit: false,
            at_time: None,
        }
    }
}

impl Automation {
    pub fn any(&self) -> bool {
        self.on_device
            || self.every_min.is_some()
            || self.on_change_min.is_some()
            || self.on_idle_min.is_some()
            || self.on_start
            || self.on_exit
            || self.at_time.is_some()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AtTime {
    pub hour: u32,
    pub minute: u32,
    /// Monday = 0. Empty means every day.
    #[serde(default)]
    pub weekdays: Vec<u32>,
    /// 1 to 31; 31 also means the last day of shorter months.
    #[serde(default)]
    pub month_day: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_old_number_of_files_becomes_automatic_unless_it_was_changed() {
        let files = |json: &str| serde_json::from_str::<Rules>(json).unwrap().files;
        assert_eq!(files("{}"), 0);
        assert_eq!(files(r#"{"parallel":4}"#), 0, "nobody had chosen it");
        assert_eq!(files(r#"{"parallel":2}"#), 2);
        assert_eq!(files(r#"{"files":4}"#), 4, "somebody has chosen it");
        let rules = Rules { files: 7, verify: false, ..Default::default() };
        assert_eq!(serde_json::from_str::<Rules>(&serde_json::to_string(&rules).unwrap()).unwrap(), rules);
    }
}
