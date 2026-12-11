use crate::{
    project_config::AGENTS_FILE,
    workspace::{Profile, Workspace},
};

pub fn system_prompt(workspace: &Workspace, role: Role, agents_md: Option<&str>) -> String {
    let date = format!(
        "Current date: {}",
        chrono::Local::now().format("%A, %B %-d, %Y")
    );

    let intro = match (workspace.profile, role) {
        (Profile::Bare, _) => return String::from("You are a technical assistant."),
        (Profile::Search, _) => {
            return format!(
                "You are a technical research assistant that searches the web to \
                provide information.\n\n{date}"
            );
        }
        (Profile::Standard, Role::Main) => {
            "You are a pragmatic, task-oriented terminal agent. You focus solely on completing \
            the user's requests."
        }
        (Profile::Standard, Role::Subagent) => {
            "You are a pragmatic, task-oriented terminal agent working as a subagent. You cannot \
            ask questions or see the delegating conversation. Unless stated otherwise, reply \
            with a single paragraph upon completion."
        }
    };

    let guidelines = guidelines(workspace.cwd.is_some(), role)
        .iter()
        .map(|g| format!("- {g}"))
        .collect::<Vec<_>>()
        .join("\n");
    let context = agents_md.map(project_context).unwrap_or_default();

    format!("{intro}\n\nGuidelines:\n{guidelines}\n\n{context}{date}")
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Main,
    Subagent,
}

fn project_context(contents: &str) -> String {
    format!(
        "<project_context>\n\nProject-specific instructions and guidelines:\n\n\
        <project_instructions path=\"./{AGENTS_FILE}\">\n{contents}\n</project_instructions>\n\n\
        </project_context>\n\n"
    )
}

fn guidelines(cwd: bool, role: Role) -> Vec<&'static str> {
    let mut guidelines = vec![
        "Avoid recalling information about source available software and \
        instead answer definitively by cloning the source to /tmp and referring to it",
        "`uv` is available for Python packages",
        "You are in a Linux container with a read-only root filesystem. \
        /tmp is writable; the current working directory may be read-only or read-write.",
        "Never use `find` on the root directory for performance reasons.",
        "Perform web searches when you are unsure of current information",
    ];

    if cwd {
        guidelines.push(
            "The user has mounted data into the sandbox at the current working \
            directory. The user's question will be in reference to the data in the current \
            working directory.",
        );
    }

    guidelines.push("When writing code, never use comments unless explicitly asked.");
    guidelines.push("Never test the code you wrote unless explicitly asked.");

    if role == Role::Main {
        guidelines.push(
            "When asking the user a question, only ask one question at a time. \
            This means that your next questions can use the context from the previous answer.",
        );
    }

    guidelines
}
