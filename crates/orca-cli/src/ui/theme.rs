//! The CLI's colours. The accent is the purple of the web UI (`--primary`, hsl(276 85% 72%)),
//! taken a little deeper so it reads on light terminal backgrounds as well as dark ones.

/// The markup name of the accent colour: `[accent]text[/]`, `[black on accent]chip[/]`.
pub const ACCENT: &str = "accent";

/// The accent in the 256-colour palette (#af5fff).
pub const ACCENT_XTERM: u8 = 135;

/// A lighter purple for large filled areas next to the accent (#af87ff).
pub const ACCENT_LIGHT_XTERM: u8 = 141;
