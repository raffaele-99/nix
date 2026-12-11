use ratatui::style::{Color, Modifier, Style};

// Colours come from the terminal's palette rather than fixed RGB values, so
// rai follows the user's theme, including light/dark switches. Readable text
// uses the terminal's default foreground; accents use ANSI slots 1–6.
pub const TEXT: Color = Color::Reset;
pub const MUTED: Color = TEXT;
pub const DIM: Color = TEXT;
pub const BORDER: Color = TEXT;
pub const ACCENT: Color = Color::Indexed(4); // blue
pub const BORDER_ACCENT: Color = Color::Indexed(6); // cyan
pub const SUCCESS: Color = Color::Indexed(2); // green
pub const ERROR: Color = Color::Indexed(1); // red
pub const WARNING: Color = Color::Indexed(3); // yellow
const MAGENTA: Color = Color::Indexed(5);

pub const THINKING_TEXT: Color = MUTED;
pub const TOOL_TITLE: Color = TEXT;
pub const TOOL_OUTPUT: Color = MUTED;
pub const MD_HEADING: Color = MAGENTA;
pub const MD_LINK: Color = ACCENT;
pub const MD_LINK_URL: Color = BORDER_ACCENT;
pub const MD_CODE: Color = BORDER_ACCENT;
pub const MD_CODE_BLOCK: Color = TEXT;
pub const MD_CODE_BLOCK_BORDER: Color = BORDER;
pub const MD_QUOTE: Color = MUTED;
pub const MD_QUOTE_BORDER: Color = BORDER;
pub const MD_HR: Color = BORDER;
pub const MD_LIST_BULLET: Color = BORDER_ACCENT;
pub const SYNTAX_COMMENT: Color = MUTED;
pub const SYNTAX_KEYWORD: Color = MAGENTA;
pub const SYNTAX_FUNCTION: Color = ACCENT;
pub const SYNTAX_VARIABLE: Color = TEXT;
pub const SYNTAX_STRING: Color = SUCCESS;
pub const SYNTAX_NUMBER: Color = WARNING;
pub const SYNTAX_TYPE: Color = BORDER_ACCENT;
pub const SYNTAX_OPERATOR: Color = ERROR;
pub const SYNTAX_PUNCTUATION: Color = MUTED;
pub const THINKING_OFF: Color = MUTED;
pub const BASH_MODE: Color = WARNING;

// Rails mark user messages and tool calls in place of background fills, which
// can't be chosen to suit every terminal palette.
pub const USER_MESSAGE_RAIL: Color = ACCENT;
pub const TOOL_PENDING_RAIL: Color = WARNING;
pub const TOOL_SUCCESS_RAIL: Color = SUCCESS;
pub const TOOL_ERROR_RAIL: Color = ERROR;

pub fn fg(color: Color) -> Style {
    Style::default().fg(color)
}

pub fn bold(color: Color) -> Style {
    fg(color).add_modifier(Modifier::BOLD)
}

pub fn selected() -> Style {
    Style::default().add_modifier(Modifier::REVERSED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{markdown, term::ansi};
    use ratatui::text::{Line, Span};

    #[test]
    fn text_roles_use_the_terminal_foreground() {
        for role in [TEXT, MUTED, DIM, TOOL_OUTPUT] {
            let line = Line::from(Span::styled("label", fg(role)));
            assert_eq!(ansi(&line, 5), "\x1b[0mlabel\x1b[0m");
        }
    }

    #[test]
    fn highlighted_code_uses_the_terminal_palette() {
        let code = markdown::highlight_file("fn main() { 42 }", "test.rs");
        let spans = &code[0];
        assert!(spans.iter().any(|s| s.style.fg == Some(TEXT)));
        assert!(spans.iter().any(|s| matches!(s.style.fg, Some(Color::Indexed(1..=6)))));
        assert!(
            spans
                .iter()
                .all(|s| matches!(s.style.fg, Some(Color::Reset | Color::Indexed(1..=6))))
        );
    }
}
