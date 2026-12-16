/// Which surface a highlighted `/model` entry applies to on Enter. Ctrl+T
/// cycles through the variants while a runtime model picker is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModelPickerTarget {
    /// Switch the active session's model (today's Enter behavior).
    #[default]
    Current,
    /// Persist provider.default_model (+ effort), the Ctrl+O path.
    Default,
    /// Persist the swarm agent model (global config or session override).
    Swarm,
    /// Persist the memory extraction model; OpenAI/Claude routes only.
    Memory,
}

impl ModelPickerTarget {
    /// Current -> Default -> Swarm -> Memory -> Current.
    pub fn next(self) -> Self {
        match self {
            Self::Current => Self::Default,
            Self::Default => Self::Swarm,
            Self::Swarm => Self::Memory,
            Self::Memory => Self::Current,
        }
    }

    /// Short uppercase label for hints and notices.
    pub fn label(self) -> &'static str {
        match self {
            Self::Current => "CURRENT",
            Self::Default => "DEFAULT",
            Self::Swarm => "SWARM",
            Self::Memory => "MEMORY",
        }
    }
}
