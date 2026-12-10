pub struct Command {
    pub name: &'static str,
    pub description: &'static str,
}

pub const COMMANDS: &[Command] = &[
    Command {
        name: "new",
        description: "Start a new conversation",
    },
    Command {
        name: "btw",
        description: "Ask a side question in a new branch from the latest stable node",
    },
    Command {
        name: "or-model",
        description: "Pin an OpenRouter provider for the current model",
    },
    Command {
        name: "daybreak",
        description: "Toggle Daybreak, or set it with blue, red or off",
    },
    Command {
        name: "subagent-model",
        description: "Pick the subagent model, or set it with inherit or <provider>/<id>",
    },
    Command {
        name: "clear",
        description: "Clear the context for the next message, keeping the history visible",
    },
    Command {
        name: "goal",
        description: "Set a long-running goal the agent pursues until complete",
    },
    Command {
        name: "goal-resume",
        description: "Resume the last goal without resetting the context",
    },
    Command {
        name: "goal-limit",
        description: "Hand over to a fresh context at a context usage percentage (e.g. 50%, off or now)",
    },
    Command {
        name: "goal-lock",
        description: "Toggle whether the agent can mark the goal complete",
    },
    Command {
        name: "goal-last-lap",
        description: "Let the current goal finish without resetting the context (on/off, toggles by default)",
    },
    Command {
        name: "parent",
        description: "Return from a subagent to its parent conversation",
    },
];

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
