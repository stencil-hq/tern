//! The preset styles as bundles of parts ([`PromptStyle::parts`]): each
//! modeled on a widely used prompt theme, close to it in the parts Tern
//! offers rather than in every detail.

use super::{
	PromptShape, PromptStyle,
	design::{
		Clock, DirFormat, Fill, Frame, Gap, GitFormat, Palette, PromptChar, Resolved, Separator,
	},
	model::Layout,
};

/// powerlevel10k's wizard right side, `vi_mode` aside.
const P10K_RIGHT: &[&str] = &[
	"status",
	"command_execution_time",
	"background_jobs",
	"direnv",
	"asdf",
	"virtualenv",
	"anaconda",
	"pyenv",
	"goenv",
	"nodenv",
	"nvm",
	"nodeenv",
	"node_version",
	"go_version",
	"rust_version",
	"rbenv",
	"rvm",
	"fvm",
	"luaenv",
	"jenv",
	"plenv",
	"perlbrew",
	"phpenv",
	"scalaenv",
	"haskell_stack",
	"kubecontext",
	"terraform",
	"aws",
	"aws_eb_env",
	"azure",
	"gcloud",
	"google_app_cred",
	"toolbox",
	"context",
	"nordvpn",
	"ranger",
	"yazi",
	"nnn",
	"lf",
	"xplr",
	"vim_shell",
	"midnight_commander",
	"nix_shell",
	"chezmoi_shell",
	"todo",
	"timewarrior",
	"taskwarrior",
	"per_directory_history",
];

impl PromptStyle {
	/// The preset's design, every part decided. [`Self::Imported`], which
	/// parts don't apply to, has `tern`'s.
	#[must_use]
	pub fn parts(self) -> Resolved {
		let base = Resolved {
			palette:   Palette::Tern,
			fill:      Fill::Blocks,
			shape:     PromptShape::Rounded,
			frame:     Frame::None,
			line_end:  false,
			gap:       Gap::None,
			char:      PromptChar::Chevron,
			separator: Separator::Space,
			git:       GitFormat::Counts,
			dir:       DirFormat::Full,
			icons:     true,
			spaced:    true,
			clock:     Clock::H24Seconds,
			layout:    self.default_layout(),
			collapse:  true,
		};
		let text =
			|palette, separator| Resolved { palette, fill: Fill::Text, separator, ..base.clone() };
		let starship_blocks = |palette, shape| Resolved {
			palette,
			shape,
			git: GitFormat::Symbols,
			dir: DirFormat::Short,
			clock: Clock::H24,
			..base.clone()
		};
		match self {
			Self::Imported | Self::Tern => {
				Resolved { shape: PromptShape::Chips, dir: DirFormat::Short, spaced: false, ..base }
			},
			Self::Lean => text(Palette::Lean, Separator::Space),
			Self::Classic | Self::Rainbow => Resolved {
				palette: if self == Self::Classic {
					Palette::Classic
				} else {
					Palette::Rainbow
				},
				frame: Frame::Rounded,
				line_end: true,
				gap: Gap::Line,
				..base
			},
			Self::Pure => Resolved {
				git: GitFormat::Compact,
				icons: false,
				..text(Palette::Pure, Separator::Space)
			},
			Self::Starship => Resolved {
				git: GitFormat::Symbols,
				dir: DirFormat::Repo,
				..text(Palette::Starship, Separator::Words)
			},
			Self::Spaceship => Resolved {
				char: PromptChar::Arrow,
				git: GitFormat::Symbols,
				dir: DirFormat::Repo,
				..text(Palette::Starship, Separator::Words)
			},
			Self::Robbyrussell => Resolved {
				char: PromptChar::Arrow,
				git: GitFormat::Robby,
				dir: DirFormat::Last,
				icons: false,
				spaced: false,
				..text(Palette::Starship, Separator::Space)
			},
			Self::Agnoster => Resolved {
				palette: Palette::Agnoster,
				shape: PromptShape::Arrow,
				git: GitFormat::Compact,
				spaced: false,
				..base
			},
			Self::Catppuccin => starship_blocks(Palette::Catppuccin, PromptShape::Pill),
			Self::Gruvbox => starship_blocks(Palette::Gruvbox, PromptShape::Pill),
			Self::Pastel => starship_blocks(Palette::Pastel, PromptShape::Rounded),
			Self::Tokyonight => starship_blocks(Palette::TokyoNight, PromptShape::Fade),
		}
	}

	/// The segments the preset shows; none for [`Self::Imported`].
	#[must_use]
	pub fn default_layout(self) -> Layout {
		let names = |list: &[&str]| list.iter().map(|&e| e.to_owned()).collect();
		let p10k = |left: &[&str], extra: &[&str]| Layout {
			left:  names(left),
			right: names(&[P10K_RIGHT, extra, &["time"]].concat()),
		};
		let left = |list: &[&str]| Layout { left: names(list), right: Vec::new() };
		match self {
			Self::Imported => Layout::default(),
			Self::Tern => Layout {
				right: P10K_RIGHT
					.iter()
					.filter(|&&e| !["direnv", "anaconda"].contains(&e))
					.chain(&["time"])
					.map(|&e| e.to_owned())
					.collect(),
				..left(&["dir", "vcs"])
			},
			Self::Lean => p10k(&["os_icon", "dir", "vcs"], &[]),
			Self::Classic | Self::Rainbow => p10k(&["os_icon", "dir", "vcs"], &["vi_mode"]),
			Self::Pure => left(&["context", "dir", "vcs", "command_execution_time", "virtualenv"]),
			Self::Starship => left(&[
				"dir",
				"vcs",
				"go_version",
				"node_version",
				"virtualenv",
				"rust_version",
				"command_execution_time",
				"background_jobs",
			]),
			Self::Spaceship => left(&[
				"dir",
				"vcs",
				"node_version",
				"go_version",
				"rust_version",
				"virtualenv",
				"command_execution_time",
				"background_jobs",
			]),
			Self::Robbyrussell => left(&["dir", "vcs", "virtualenv"]),
			Self::Agnoster => left(&["status", "virtualenv", "context", "dir", "vcs"]),
			Self::Catppuccin => left(&[
				"os_icon",
				"context",
				"dir",
				"vcs",
				"rust_version",
				"go_version",
				"node_version",
				"php_version",
				"java_version",
				"haskell_stack",
				"virtualenv",
				"anaconda",
				"time",
				"command_execution_time",
			]),
			Self::Gruvbox => left(&[
				"os_icon",
				"context",
				"dir",
				"vcs",
				"rust_version",
				"go_version",
				"node_version",
				"php_version",
				"java_version",
				"haskell_stack",
				"virtualenv",
				"docker_context",
				"anaconda",
				"time",
			]),
			Self::Pastel => left(&[
				"context",
				"dir",
				"vcs",
				"virtualenv",
				"go_version",
				"haskell_stack",
				"java_version",
				"node_version",
				"rust_version",
				"docker_context",
				"time",
			]),
			Self::Tokyonight => left(&[
				"os_icon",
				"dir",
				"vcs",
				"node_version",
				"rust_version",
				"go_version",
				"php_version",
				"virtualenv",
				"time",
			]),
		}
	}
}
