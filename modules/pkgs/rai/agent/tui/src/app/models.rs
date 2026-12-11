use rai_protocol::{
    CostChange, Daybreak, EndpointList, EndpointRow, INHERIT, LaunchParams, ModelInfo, OPENROUTER,
    Pin, Request, SandboxInfo, SandboxMode, SandboxState, SubagentModel, Thinking, UsageInfo,
    now_ms, routable,
};

use super::{App, Pending, Screen};

const COST_REFRESH_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelTarget {
    Main,
    Subagent,
}

pub struct ModelChoice<'a> {
    pub choice: SubagentModel,
    pub info: Option<&'a ModelInfo>,
}

#[derive(Default)]
pub struct Picker {
    pub filter: String,
    pub sel: usize,
}

impl Picker {
    pub fn edit(&mut self, f: impl FnOnce(&mut String)) {
        f(&mut self.filter);
        self.sel = 0;
    }

    fn step(&mut self, delta: isize, len: usize) {
        if len > 0 {
            self.sel = (self.sel as isize + delta).rem_euclid(len as isize) as usize;
        }
    }

    fn matches(&self, hay: &str) -> bool {
        let hay = hay.to_lowercase();
        self.filter
            .to_lowercase()
            .split_whitespace()
            .all(|term| hay.contains(term))
    }
}

pub struct ModelPicker {
    pub picker: Picker,
    pub target: ModelTarget,
}

impl ModelPicker {
    pub fn matches<'a>(&self, models: &'a [ModelInfo]) -> Vec<ModelChoice<'a>> {
        let inherit = (self.target == ModelTarget::Subagent && self.picker.matches(INHERIT))
            .then_some(ModelChoice {
                choice: SubagentModel::Inherit,
                info: None,
            });
        inherit
            .into_iter()
            .chain(
                models
                    .iter()
                    .filter(|m| self.picker.matches(&m.key()))
                    .map(|m| ModelChoice {
                        choice: SubagentModel::Model(m.key()),
                        info: Some(m),
                    }),
            )
            .collect()
    }

    fn selected(&self, models: &[ModelInfo]) -> Option<SubagentModel> {
        self.matches(models)
            .get(self.picker.sel)
            .map(|m| m.choice.clone())
    }

    fn select(&mut self, models: &[ModelInfo], choice: &SubagentModel) {
        self.picker.sel = self
            .matches(models)
            .iter()
            .position(|m| m.choice == *choice)
            .unwrap_or(0);
    }
}

pub struct EndpointPicker {
    pub picker: Picker,
    pub model: String,
    pub rows: Vec<EndpointRow>,
    pub view_only: bool,
}

impl EndpointPicker {
    pub fn matches(&self) -> Vec<&EndpointRow> {
        self.rows
            .iter()
            .filter(|row| {
                self.picker
                    .matches(&format!("{} {} {}", row.provider, row.quant, row.tag))
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubagentOption {
    pub enabled: bool,
    pub label: &'static str,
}

pub const SUBAGENT_OPTIONS: [SubagentOption; 2] = [
    SubagentOption {
        enabled: true,
        label: "Enabled",
    },
    SubagentOption {
        enabled: false,
        label: "Disabled",
    },
];

pub struct SubagentPicker {
    pub picker: Picker,
}

impl SubagentPicker {
    pub fn matches(&self) -> Vec<SubagentOption> {
        SUBAGENT_OPTIONS
            .iter()
            .copied()
            .filter(|opt| self.picker.matches(opt.label))
            .collect()
    }

    fn selected(&self) -> Option<SubagentOption> {
        self.matches().get(self.picker.sel).copied()
    }
}

impl App {
    pub fn selected_sandbox(&self) -> Option<&SandboxInfo> {
        let id = self.settings.sandbox.as_ref()?;
        self.server.sandboxes.iter().find(|s| &s.id == id)
    }

    pub(super) fn pick_default_sandbox(&mut self) {
        if self.selected_sandbox().is_some() {
            return;
        }
        // Only ever default to the requested mode. Shared sandboxes are announced as they become
        // ready, so falling back to whichever arrives first could silently put a --ro-cwd client
        // in rw. Until the requested sandbox appears the footer shows "no sandbox".
        self.settings.sandbox = self
            .server
            .sandboxes
            .iter()
            .find(|s| s.mode == self.settings.default_mode)
            .map(|s| s.id.clone());
    }

    pub(super) fn cycle_sandbox(&mut self) {
        let sandboxes = &self.server.sandboxes;
        if sandboxes.is_empty() {
            self.error("No sandboxes available");
            return;
        }
        if sandboxes.iter().all(|s| s.mode == SandboxMode::None) {
            self.error("This workspace has no sandboxes");
            return;
        }
        let pos = self
            .settings
            .sandbox
            .as_ref()
            .and_then(|id| sandboxes.iter().position(|s| &s.id == id));
        let next = &sandboxes[pos.map_or(0, |p| (p + 1) % sandboxes.len())];
        let label = next.mode.label();
        self.settings.sandbox = Some(next.id.clone());
        self.info(format!("Sandbox: {label}"));
    }

    pub(super) fn sandbox_event(&mut self, info: SandboxInfo) {
        let state = info.state;
        let mode = info.mode;
        match self.server.sandboxes.iter_mut().find(|s| s.id == info.id) {
            Some(existing) => *existing = info,
            None => {
                self.server.sandboxes.push(info);
                self.server.sandboxes.sort_by_key(|s| s.mode as u8);
            }
        }
        self.pick_default_sandbox();
        if state == SandboxState::Gone {
            match mode {
                SandboxMode::Session => self.error("Sandbox gone"),
                mode => self.error(format!("Sandbox {} exited, restarting", mode.label())),
            }
        }
    }

    pub(super) fn ready_sandbox(&mut self) -> Option<String> {
        let Some(sandbox) = self.selected_sandbox() else {
            self.error("No sandbox available");
            return None;
        };
        match (sandbox.state, sandbox.mode) {
            (SandboxState::Ready, _) => Some(sandbox.id.clone()),
            (SandboxState::Gone, SandboxMode::Session) => {
                self.error("Sandbox gone");
                None
            }
            _ => {
                self.error("Sandbox starting");
                None
            }
        }
    }

    pub(super) fn launch_params(&self, sandbox: String) -> LaunchParams {
        LaunchParams {
            sandbox,
            model: self.settings.model.clone(),
            thinking: self.effective_thinking(),
            daybreak: self.settings.daybreak,
            subagent_model: self.settings.subagent_model.clone(),
            subagents: self.server.subagents && self.settings.subagents,
        }
    }

    pub fn effective_thinking(&self) -> Thinking {
        match self.current_model() {
            Some(model) => model.clamp_thinking(self.settings.thinking),
            None => self.settings.thinking,
        }
    }

    pub(super) fn cycle_thinking(&mut self) {
        let Some(model) = self.current_model() else {
            self.error("No model selected");
            return;
        };
        if !model.reasoning() {
            self.info("Thinking: off (the model does not support thinking)");
            return;
        }
        let next = model.next_thinking(self.effective_thinking());
        self.settings.thinking = next;
        self.info(format!("Thinking: {next}"));
    }

    pub fn daybreak_label(&self) -> Option<String> {
        let program = self.settings.daybreak?;
        let sent = self.current_model().is_some_and(ModelInfo::supports_daybreak);
        Some(match sent {
            true => format!("daybreak:{program}"),
            false => format!("daybreak:{program} (n/a)"),
        })
    }

    pub(crate) fn set_daybreak(&mut self, args: &[&str]) {
        let next = match args {
            [] => match self.settings.daybreak {
                Some(_) => None,
                None => Some(self.settings.last_daybreak),
            },
            ["off"] => None,
            [program] => match program.parse::<Daybreak>() {
                Ok(program) => Some(program),
                Err(_) => {
                    self.error(format!(
                        "Unknown Daybreak option '{program}'; use blue, red or off"
                    ));
                    return;
                }
            },
            _ => {
                self.error("/daybreak takes at most one argument: blue, red or off");
                return;
            }
        };
        self.editor.take();
        if let Some(program) = next {
            self.settings.last_daybreak = program;
        }
        self.settings.daybreak = next;
        match (next, self.current_model()) {
            (None, _) => self.info("Daybreak off"),
            (Some(program), Some(model)) if model.supports_daybreak() => {
                self.info(format!("Daybreak {program}"))
            }
            (Some(program), _) => self.info(format!(
                "Daybreak {program} (not sent for {})",
                self.settings.model
            )),
        }
    }

    fn model_info(&self, key: &str) -> Option<&ModelInfo> {
        self.server.models.iter().find(|m| m.key() == key)
    }

    pub fn current_model(&self) -> Option<&ModelInfo> {
        self.model_info(&self.settings.model)
    }

    pub fn subagent_model_info(&self) -> Option<&ModelInfo> {
        match self.settings.subagent_model.key() {
            Some(key) => self.model_info(key),
            None => self.current_model(),
        }
    }

    pub fn model_selected(&self, target: ModelTarget) -> SubagentModel {
        match target {
            ModelTarget::Main => SubagentModel::Model(self.settings.model.clone()),
            ModelTarget::Subagent => self.settings.subagent_model.clone(),
        }
    }

    pub(super) fn warn_unpinned(&mut self, key: &str, command: &str) {
        if self.model_info(key).is_some_and(routable) && !self.server.pins.contains_key(key) {
            self.error(format!(
                "No OpenRouter provider pinned for {key}. Run {command} to pin one."
            ));
        }
    }

    pub(super) fn open_models(&mut self, target: ModelTarget) {
        if self.server.models.is_empty() {
            self.error("No models available");
            return;
        }
        let mut picker = ModelPicker {
            picker: Picker::default(),
            target,
        };
        picker.select(&self.server.models, &self.model_selected(target));
        self.keymap.reset();
        self.screen = Screen::Models(picker);
    }

    pub(super) fn on_models(&mut self, models: Vec<rai_protocol::ModelInfo>) {
        let had_model = self.current_model().is_some();
        let selected = match &self.screen {
            Screen::Models(p) => p.selected(&self.server.models),
            _ => None,
        };
        self.server.models = models;
        if let (Some(selected), Screen::Models(p)) = (selected, &mut self.screen) {
            p.select(&self.server.models, &selected);
        }
        if had_model && self.current_model().is_none() {
            self.error(format!(
                "Model {} is no longer available after model refresh",
                self.settings.model
            ));
        }
    }

    pub(super) fn close_picker(&mut self) {
        self.keymap.reset();
        self.screen = Screen::Prompt;
    }

    pub(super) fn picker_mut(&mut self) -> Option<&mut Picker> {
        match &mut self.screen {
            Screen::Models(p) => Some(&mut p.picker),
            Screen::Endpoints(p) => Some(&mut p.picker),
            Screen::SubagentStatus(p) => Some(&mut p.picker),
            _ => None,
        }
    }

    pub(super) fn move_picker(&mut self, delta: isize) {
        let len = match &self.screen {
            Screen::Models(p) => p.matches(&self.server.models).len(),
            Screen::Endpoints(p) => p.matches().len(),
            Screen::SubagentStatus(p) => p.matches().len(),
            _ => return,
        };
        if let Some(p) = self.picker_mut() {
            p.step(delta, len);
        }
    }

    pub(super) fn pick(&mut self) {
        match &self.screen {
            Screen::Models(_) => self.pick_model(),
            Screen::Endpoints(_) => self.pick_endpoint(),
            Screen::SubagentStatus(_) => self.pick_subagent_status(),
            _ => {}
        }
    }

    fn pick_model(&mut self) {
        let Screen::Models(p) = &self.screen else {
            return;
        };
        let target = p.target;
        let Some(choice) = p.selected(&self.server.models) else {
            return;
        };
        self.close_picker();
        let key = match (target, choice) {
            (ModelTarget::Subagent, choice) => {
                self.set_subagent_model(choice);
                return;
            }
            (ModelTarget::Main, SubagentModel::Model(key)) => key,
            (ModelTarget::Main, SubagentModel::Inherit) => return,
        };
        self.settings.model = key.clone();
        self.info(format!("Model: {key}"));
        self.warn_unpinned(&key, "/or-model");
        self.refresh_pin();
        self.usage.reset();
        self.request_usage(true);
    }

    pub(super) fn set_subagent_model(&mut self, choice: SubagentModel) {
        if let Some(key) = choice.key() {
            if self.model_info(key).is_none() {
                self.error(format!("Unknown model '{key}'"));
                return;
            }
            self.warn_unpinned(key, "/or-model subagent");
        }
        self.info(format!("Subagent model: {}", choice.label()));
        self.settings.subagent_model = choice;
    }

    pub(super) fn open_subagent_status(&mut self) {
        if !self.server.subagents {
            self.error("Subagents are not available in this workspace");
            return;
        }
        let sel = SUBAGENT_OPTIONS
            .iter()
            .position(|opt| opt.enabled == self.settings.subagents)
            .unwrap_or(0);
        self.keymap.reset();
        self.screen = Screen::SubagentStatus(SubagentPicker {
            picker: Picker {
                filter: String::new(),
                sel,
            },
        });
    }

    pub(super) fn set_subagent_status(&mut self, enabled: bool) {
        if !self.server.subagents {
            self.error("Subagents are not available in this workspace");
            return;
        }
        self.settings.subagents = enabled;
        self.info(match enabled {
            true => "Subagents: enabled",
            false => "Subagents: disabled",
        });
        if self.server.goal.is_some() {
            self.send(Request::GoalSubagents { subagents: enabled }, Pending::Goal);
        }
    }

    fn pick_subagent_status(&mut self) {
        let Screen::SubagentStatus(p) = &self.screen else {
            return;
        };
        let Some(choice) = p.selected() else {
            return;
        };
        self.close_picker();
        self.set_subagent_status(choice.enabled);
    }

    pub(super) fn request_usage(&mut self, force: bool) {
        if self.usage.inflight && !force {
            return;
        }
        let Some(key) = self.current_model().map(ModelInfo::key) else {
            return;
        };
        self.usage.start();
        self.send(Request::Usage { model: key }, Pending::Usage);
    }

    pub(super) fn on_usage(&mut self, info: Option<UsageInfo>) {
        self.usage.inflight = false;
        if let Some(info) = info
            && info.model == self.settings.model
        {
            self.usage.info = Some(info);
        }
    }

    pub(super) fn refresh_pin(&mut self) {
        let Some(model) = self.current_model().filter(|m| routable(m)) else {
            return;
        };
        let key = model.key();
        let stale = self.server.pins.get(&key).is_some_and(|pin| {
            pin.cost_at
                .is_none_or(|at| now_ms().saturating_sub(at) >= COST_REFRESH_MS)
        });
        if stale {
            self.send(Request::RefreshPin { model: key }, Pending::RefreshPin);
        }
    }

    pub(super) fn on_pin_cost(&mut self, change: CostChange) {
        let Some(cost) = change.pin.cost else {
            return;
        };
        let change_text = match change.previous {
            Some(previous) => format!("{} → {}", crate::ui::cost(previous), crate::ui::cost(cost)),
            None => crate::ui::cost(cost),
        };
        self.info(format!(
            "OpenRouter estimated cost for {} ({} {}) updated: {change_text}.",
            change.model, change.pin.provider, change.pin.quant
        ));
        self.server.pins.insert(change.model, change.pin);
    }

    pub(super) fn open_endpoints(&mut self, target: ModelTarget) {
        let model = match target {
            ModelTarget::Main => self.current_model(),
            ModelTarget::Subagent => self.subagent_model_info(),
        };
        let Some(model) = model else {
            return;
        };
        if model.provider != OPENROUTER {
            let which = match target {
                ModelTarget::Main => "an OpenRouter model",
                ModelTarget::Subagent => "an OpenRouter subagent model",
            };
            self.error(format!("/or-model: select {which} first."));
            return;
        }
        let key = model.key();
        self.editor.take();
        self.info(format!("Fetching endpoints for {key}…"));
        self.send(Request::Endpoints { model: key }, Pending::Endpoints);
    }

    pub(super) fn on_endpoints(&mut self, list: EndpointList) {
        let mut rows = list.rows;
        rows.sort_by(|a, b| a.cost().total_cmp(&b.cost()));
        if rows.is_empty() {
            self.error(format!("No tool-capable endpoints for {}.", list.model));
            return;
        }
        let sel = self
            .server
            .pins
            .get(&list.model)
            .and_then(|pin| rows.iter().position(|row| row.tag == pin.tag))
            .unwrap_or(0);
        let view_only = self.model_info(&list.model).is_some_and(|m| !routable(m));
        self.keymap.reset();
        self.screen = Screen::Endpoints(EndpointPicker {
            picker: Picker {
                filter: String::new(),
                sel,
            },
            model: list.model,
            rows,
            view_only,
        });
    }

    fn pick_endpoint(&mut self) {
        let Screen::Endpoints(p) = &self.screen else {
            return;
        };
        let Some(row) = p.matches().get(p.picker.sel).map(|row| (*row).clone()) else {
            return;
        };
        let view_only = p.view_only;
        let model = p.model.clone();
        self.close_picker();
        if view_only {
            return;
        }
        let now = now_ms();
        let pin = Pin {
            tag: row.tag.clone(),
            provider: row.provider.clone(),
            quant: row.quant.clone(),
            cost: Some(row.cost()),
            cost_at: Some(now),
            pinned_at: now,
        };
        self.server.pins.insert(model.clone(), pin.clone());
        self.send(
            Request::Pin {
                model: model.clone(),
                pin,
            },
            Pending::Pin,
        );
        self.info(format!("{model} → {} ({})", row.provider, row.quant));
    }

    pub fn pin_label(&self) -> Option<String> {
        let model = self.current_model()?;
        if model.provider != OPENROUTER {
            return None;
        }
        match self.server.pins.get(&model.key()) {
            Some(pin) => Some(match pin.cost {
                Some(cost) => format!("{} {}", pin.provider, crate::ui::cost(cost)),
                None => pin.provider.clone(),
            }),
            None if routable(model) => Some("unpinned".to_string()),
            None => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subagent_picker_filters_and_selects() {
        let mut picker = SubagentPicker {
            picker: Picker::default(),
        };
        assert_eq!(picker.matches().len(), 2);
        assert_eq!(picker.selected().map(|o| o.enabled), Some(true));

        picker.picker.step(1, 2);
        assert_eq!(picker.selected().map(|o| o.enabled), Some(false));

        picker.picker.edit(|f| f.push_str("dis"));
        assert_eq!(picker.matches().len(), 1);
        assert_eq!(picker.selected().map(|o| o.label), Some("Disabled"));
    }
}
