//! Pure state-machine controller for the first-run NeeView import wizard.

use std::path::Path;

use lt_settings::neeview::apply::{ProfileApplyReport, ProfileTarget, apply_to_profile};
use lt_settings::neeview::paths::{PathMap, PathStyle};
use lt_settings::neeview::schema::Schema;
use lt_settings::neeview::source::Profile;
use lt_settings::neeview::{ImportPlan, dry_run};

/// Current step of the first-run NeeView import wizard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WizardStep {
    /// Introduces safe import guarantees (read-only source, rollback, no caches/plugins).
    Welcome,
    /// Collects source profile directory / `.nvzip` path and Windows -> native path mappings.
    SourceAndMapping,
    /// Displays structured dry-run counts, declines, conflicts, and unresolved roots.
    Review,
    /// Displays the committed (or idempotent no-op) apply summary.
    Complete,
}

impl WizardStep {
    /// Human-readable title for the step header and accessible dialog name.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Welcome => "Import from NeeView",
            Self::SourceAndMapping => "Select Source and Path Mappings",
            Self::Review => "Review Dry-Run Summary",
            Self::Complete => "Import Complete",
        }
    }

    /// 1-based step index out of 4.
    #[must_use]
    pub const fn number(self) -> u8 {
        match self {
            Self::Welcome => 1,
            Self::SourceAndMapping => 2,
            Self::Review => 3,
            Self::Complete => 4,
        }
    }
}

/// Pure, headless-testable controller driving the first-run NeeView import wizard.
#[derive(Clone, Debug)]
pub struct ImportWizardController {
    step: WizardStep,
    target: ProfileTarget,
    source_path: String,
    path_rules: Vec<String>,
    path_style: PathStyle,
    plan: Option<ImportPlan>,
    apply_report: Option<ProfileApplyReport>,
    error: Option<String>,
    skipped: bool,
}

impl ImportWizardController {
    /// Creates a new wizard targeting `target` at [`WizardStep::Welcome`].
    #[must_use]
    pub fn new(target: ProfileTarget) -> Self {
        Self {
            step: WizardStep::Welcome,
            target,
            source_path: String::new(),
            path_rules: Vec::new(),
            path_style: PathStyle::native(),
            plan: None,
            apply_report: None,
            error: None,
            skipped: false,
        }
    }

    /// Overrides the native path style used when parsing `--map` rules.
    #[must_use]
    pub const fn with_path_style(mut self, style: PathStyle) -> Self {
        self.path_style = style;
        self
    }

    /// Current wizard step.
    #[must_use]
    pub const fn step(&self) -> WizardStep {
        self.step
    }

    /// Destination Leafturn profile directories.
    #[must_use]
    pub const fn target(&self) -> &ProfileTarget {
        &self.target
    }

    /// Currently entered NeeView profile directory or `.nvzip` backup path.
    #[must_use]
    pub fn source_path(&self) -> &str {
        &self.source_path
    }

    /// Configured Windows-to-native path mapping rules (`<windows>=<native>`).
    #[must_use]
    pub fn path_rules(&self) -> &[String] {
        &self.path_rules
    }

    /// Most recent dry-run plan, available on [`WizardStep::Review`] and [`WizardStep::Complete`].
    #[must_use]
    pub const fn plan(&self) -> Option<&ImportPlan> {
        self.plan.as_ref()
    }

    /// Result of applying the plan, available on [`WizardStep::Complete`].
    #[must_use]
    pub const fn apply_report(&self) -> Option<&ProfileApplyReport> {
        self.apply_report.as_ref()
    }

    /// Most recent validation, dry-run, or apply error message, if any.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Whether the user chose to skip the first-run import.
    #[must_use]
    pub const fn is_skipped(&self) -> bool {
        self.skipped
    }

    /// Advances from [`WizardStep::Welcome`] to [`WizardStep::SourceAndMapping`].
    pub fn begin(&mut self) {
        if self.step == WizardStep::Welcome {
            self.step = WizardStep::SourceAndMapping;
            self.error = None;
        }
    }

    /// Records the first-run dismissal without changing settings or library.
    pub fn skip(&mut self) -> Result<(), String> {
        self.target.dismiss_first_run_import().map_err(|error| {
            let message = format!("Could not save the import dismissal: {error}");
            self.error = Some(message.clone());
            message
        })?;
        self.skipped = true;
        self.error = None;
        Ok(())
    }

    /// Sets the source profile directory or backup `.nvzip` path.
    pub fn set_source_path(&mut self, path: impl Into<String>) {
        self.source_path = path.into();
        self.plan = None;
        self.error = None;
    }

    /// Validates and appends a Windows-to-native path mapping rule such as
    /// `D:\Manga=/mnt/manga` or `\\NAS\Comics=/mnt/comics`.
    pub fn add_mapping_rule(&mut self, rule: &str) -> Result<(), String> {
        let trimmed = rule.trim();
        if trimmed.is_empty() {
            let message = "Enter a mapping rule like D:\\Manga=/mnt/manga".to_owned();
            self.error = Some(message.clone());
            return Err(message);
        }
        if self.path_rules.iter().any(|existing| existing == trimmed) {
            self.error = None;
            return Ok(());
        }
        let mut validator = PathMap::new(self.path_style);
        for rule in self.path_rules.iter().map(String::as_str).chain([trimmed]) {
            validator.add_rule(rule).map_err(|error| {
                let message = error.to_string();
                self.error = Some(message.clone());
                message
            })?;
        }
        self.path_rules.push(trimmed.to_owned());
        self.plan = None;
        self.error = None;
        Ok(())
    }

    /// Removes the path mapping rule at `index`, if present.
    pub fn remove_mapping_rule(&mut self, index: usize) {
        if index < self.path_rules.len() {
            self.path_rules.remove(index);
            self.plan = None;
            self.error = None;
        }
    }

    /// Returns to the previous step when allowed.
    pub fn back(&mut self) {
        self.error = None;
        match self.step {
            WizardStep::SourceAndMapping => self.step = WizardStep::Welcome,
            WizardStep::Review => self.step = WizardStep::SourceAndMapping,
            WizardStep::Welcome | WizardStep::Complete => {}
        }
    }

    /// Runs a read-only dry run against the configured source and mapping rules,
    /// advancing to [`WizardStep::Review`] on success.
    pub fn run_dry_run(&mut self) -> Result<&ImportPlan, String> {
        let source = self.source_path.trim();
        if source.is_empty() {
            let message = "Choose a NeeView profile folder or .nvzip backup first".to_owned();
            self.error = Some(message.clone());
            return Err(message);
        }
        let mut map = PathMap::new(self.path_style);
        for rule in &self.path_rules {
            map.add_rule(rule).map_err(|error| {
                let message = error.to_string();
                self.error = Some(message.clone());
                message
            })?;
        }
        let profile = Profile::open(Path::new(source)).map_err(|error| {
            let message = error.to_string();
            self.error = Some(message.clone());
            message
        })?;
        let plan = dry_run(&profile, Schema::neeview_46_3(), &map, None).map_err(|error| {
            let message = error.to_string();
            self.error = Some(message.clone());
            message
        })?;
        self.plan = Some(plan);
        self.apply_report = None;
        self.error = None;
        self.step = WizardStep::Review;
        Ok(self.plan.as_ref().expect("plan was just stored"))
    }

    /// Applies the reviewed dry-run plan atomically into [`Self::target`],
    /// advancing to [`WizardStep::Complete`] on success.
    pub fn apply(&mut self) -> Result<&ProfileApplyReport, String> {
        let Some(plan) = self.plan.as_ref() else {
            let message = "Run a dry-run preview before applying".to_owned();
            self.error = Some(message.clone());
            return Err(message);
        };
        let report = apply_to_profile(plan, &self.target).map_err(|error| {
            let message = error.to_string();
            self.error = Some(message.clone());
            message
        })?;
        self.apply_report = Some(report);
        self.error = None;
        self.step = WizardStep::Complete;
        Ok(self
            .apply_report
            .as_ref()
            .expect("apply report was just stored"))
    }
}
