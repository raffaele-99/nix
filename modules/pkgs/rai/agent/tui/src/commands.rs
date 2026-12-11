use crate::app::App;

pub enum Run {
    Plain(fn(&mut App)),
    Rest(fn(&mut App, &str)),
    Words(fn(&mut App, &[&str])),
}

pub struct Command {
    pub name: &'static str,
    pub description: &'static str,
    pub run: Run,
}

const fn command(name: &'static str, description: &'static str, run: Run) -> Command {
    Command {
        name,
        description,
        run,
    }
}

pub const COMMANDS: &[Command] = &[
    command("new", "Start a new conversation", Run::Plain(App::cmd_new)),
    command(
        "btw",
        "Ask a side question in a new branch from the latest stable node",
        Run::Rest(App::btw),
    ),
    command(
        "or-model",
        "Pin an OpenRouter provider for the current model",
        Run::Words(App::cmd_or_model),
    ),
    command(
        "daybreak",
        "Toggle Daybreak, or set it with blue, red or off",
        Run::Words(App::set_daybreak),
    ),
    command(
        "subagent-model",
        "Pick the subagent model, or set it with inherit or <provider>/<id>",
        Run::Words(App::cmd_subagent_model),
    ),
    command(
        "subagent-status",
        "Enable or disable subagent creation",
        Run::Words(App::cmd_subagent_status),
    ),
    command(
        "clear",
        "Clear the context for the next message, keeping the history visible",
        Run::Plain(App::toggle_clear),
    ),
    command(
        "goal",
        "Set a long-running goal the agent pursues until complete",
        Run::Rest(App::cmd_goal),
    ),
    command(
        "goal-resume",
        "Resume the last goal without resetting the context",
        Run::Plain(|app| app.start_goal(None)),
    ),
    command(
        "goal-limit",
        "Hand over to a fresh context at a context usage percentage (e.g. 50%, off or now)",
        Run::Words(App::set_goal_limit),
    ),
    command(
        "goal-lock",
        "Toggle whether the agent can mark the goal complete",
        Run::Plain(App::cmd_goal_lock),
    ),
    command(
        "goal-last-lap",
        "Let the current goal finish without resetting the context (on/off, toggles by default)",
        Run::Words(App::goal_last_lap),
    ),
    command(
        "parent",
        "Return from a subagent to its parent conversation",
        Run::Plain(App::cmd_parent),
    ),
];

pub fn find(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.name == name)
}

pub fn matching(query: &str) -> Vec<&'static Command> {
    let tokens: Vec<String> = query
        .split(|c: char| c.is_whitespace() || c == '/')
        .filter(|t| !t.is_empty())
        .map(str::to_lowercase)
        .collect();
    let mut scored: Vec<(f64, &'static Command)> = COMMANDS
        .iter()
        .filter_map(|command| {
            let text: Vec<char> = command.name.to_lowercase().chars().collect();
            tokens
                .iter()
                .map(|token| score(&token.chars().collect::<Vec<_>>(), &text))
                .sum::<Option<f64>>()
                .map(|total| (total, command))
        })
        .collect();
    scored.sort_by(|a, b| a.0.total_cmp(&b.0));
    scored.into_iter().map(|(_, command)| command).collect()
}

fn score(query: &[char], text: &[char]) -> Option<f64> {
    if query.len() > text.len() {
        return None;
    }
    let mut positions = Vec::with_capacity(query.len());
    let mut from = 0;
    for &c in query {
        let i = from + text[from..].iter().position(|&t| t == c)?;
        positions.push(i);
        from = i + 1;
    }
    let mut best = score_positions(text, &positions);
    for start in 0..=text.len() - query.len() {
        if text[start..start + query.len()] == *query {
            let contiguous: Vec<usize> = (start..start + query.len()).collect();
            best = best.min(score_positions(text, &contiguous));
        }
    }
    if query == text {
        best -= 100.0;
    }
    Some(best)
}

fn score_positions(text: &[char], positions: &[usize]) -> f64 {
    let mut score = 0.0;
    let mut last: Option<usize> = None;
    let mut consecutive = 0.0;
    for &i in positions {
        match last {
            Some(l) if l + 1 == i => {
                consecutive += 1.0;
                score -= consecutive * 5.0;
            }
            _ => {
                consecutive = 0.0;
                if let Some(l) = last {
                    score += (i - l - 1) as f64 * 2.0;
                }
            }
        }
        if i == 0 || matches!(text[i - 1], ' ' | '\t' | '-' | '_' | '.' | '/' | ':') {
            score -= 10.0;
        }
        score += i as f64 * 0.1;
        last = Some(i);
    }
    score
}
