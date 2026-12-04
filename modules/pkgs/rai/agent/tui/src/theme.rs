#![allow(dead_code)]

use ratatui::style::{Color, Modifier, Style};

const fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub const BLACK: Color = rgb(0x080808);
pub const WHITE: Color = rgb(0xc6c6c6);
pub const GREY70: Color = rgb(0xb2b2b2);
pub const GREY58: Color = rgb(0x949494);
pub const GREY39: Color = rgb(0x626262);
pub const GREY13: Color = rgb(0x212121);
pub const GREY11: Color = rgb(0x1c1c1c);
pub const VISUAL: Color = rgb(0x323437);
pub const RED: Color = rgb(0xff5d5d);
pub const CRANBERRY: Color = rgb(0xe65e72);
pub const ORANGE: Color = rgb(0xde935f);
pub const KHAKI: Color = rgb(0xc6c684);
pub const GREEN: Color = rgb(0x8cc85f);
pub const DARKGREEN: Color = rgb(0x1a352b);
pub const EMERALD: Color = rgb(0x36c692);
pub const TURQUOISE: Color = rgb(0x79dac8);
pub const SKY: Color = rgb(0x74b2ff);
pub const LAVENDER: Color = rgb(0xadadf3);
pub const VIOLET: Color = rgb(0xcf87e8);
pub const PURPLE: Color = rgb(0xae81ff);
pub const ERROR_BG: Color = rgb(0x3a2226);

pub const ACCENT: Color = LAVENDER;
pub const BORDER: Color = GREY39;
pub const BORDER_ACCENT: Color = TURQUOISE;
pub const SUCCESS: Color = GREEN;
pub const ERROR: Color = RED;
pub const WARNING: Color = ORANGE;
pub const MUTED: Color = GREY58;
pub const DIM: Color = GREY39;
pub const TEXT: Color = WHITE;
pub const THINKING_TEXT: Color = GREY58;
pub const SELECTED_BG: Color = VISUAL;
pub const SEARCH_MATCH_BG: Color = KHAKI;
pub const SEARCH_MATCH_TEXT: Color = BLACK;
pub const USER_MESSAGE_BG: Color = GREY11;
pub const USER_MESSAGE_TEXT: Color = WHITE;
pub const TOOL_PENDING_BG: Color = GREY13;
pub const TOOL_SUCCESS_BG: Color = DARKGREEN;
pub const TOOL_ERROR_BG: Color = ERROR_BG;
pub const TOOL_TITLE: Color = WHITE;
pub const TOOL_OUTPUT: Color = GREY58;
pub const MD_HEADING: Color = VIOLET;
pub const MD_LINK: Color = GREEN;
pub const MD_LINK_URL: Color = PURPLE;
pub const MD_CODE: Color = KHAKI;
pub const MD_CODE_BLOCK: Color = WHITE;
pub const MD_CODE_BLOCK_BORDER: Color = GREY39;
pub const MD_QUOTE: Color = GREY58;
pub const MD_QUOTE_BORDER: Color = GREY39;
pub const MD_HR: Color = GREY39;
pub const MD_LIST_BULLET: Color = TURQUOISE;
pub const SYNTAX_COMMENT: Color = GREY58;
pub const SYNTAX_KEYWORD: Color = VIOLET;
pub const SYNTAX_FUNCTION: Color = SKY;
pub const SYNTAX_VARIABLE: Color = WHITE;
pub const SYNTAX_STRING: Color = KHAKI;
pub const SYNTAX_NUMBER: Color = ORANGE;
pub const SYNTAX_TYPE: Color = EMERALD;
pub const SYNTAX_OPERATOR: Color = CRANBERRY;
pub const SYNTAX_PUNCTUATION: Color = GREY70;
pub const THINKING_OFF: Color = GREY58;
pub const BASH_MODE: Color = ORANGE;

pub fn fg(color: Color) -> Style {
    Style::default().fg(color)
}

pub fn bold(color: Color) -> Style {
    fg(color).add_modifier(Modifier::BOLD)
}
