//! SSH 主机面板：列出 `~/.ssh/config` 里的主机，点一下在旁边打开 SSH。
//!
//! 面板挂在舞台左侧，展开时把舞台往右推。收起后面板整块消失。
//! 点主机不会占掉列表，SSH 开在当前焦点窗格右侧。

use stencil_ui::{
	NodeId,
	css::{Length, Property as P},
	sheet, ui,
};
use tern_icons::Icon;

use super::Tern;
use crate::{
	layout::Dir,
	session::{Launch, home_dir},
};

/// 面板宽度（px），和 Files 面板的默认宽度一致。
const WIDTH: u16 = 256;

pub(in crate::view) const SHEET: stencil_ui::Sheet = sheet!("../../styles/ssh-hosts.css");

/// 窗口里的 SSH 主机面板。
#[derive(Default)]
pub struct Panel {
	/// 是否展开。
	pub open: bool,
	/// 挂上的根节点；未挂载时为默认值。
	root:     NodeId,
	/// 最近一次读到的主机别名。
	hosts:    Vec<String>,
	/// 过滤框里的字。
	filter:   String,
	/// 已经加到舞台左边距上的宽度。
	room:     u16,
	/// 上次画过的展开状态、过滤词和主机，避免每帧重画列表。
	painted:  Option<(bool, String, Vec<String>)>,
	/// 上次让位时 Files 占的宽度。
	files:    f32,
}

/// 装上样式。面板在第一次展开时才挂载。
pub fn install(app: &mut Tern) {
	stencil_kit::add_sheets(&mut app.ui, &[SHEET]);
}

/// 面板此刻是否展开。
pub fn is_open(app: &Tern) -> bool {
	app.ssh_hosts.open
}

/// 展开或收起面板。手机上不显示。
pub fn toggle(app: &mut Tern) {
	if super::phone::on(app) {
		return;
	}
	set_open(app, !app.ssh_hosts.open);
}

/// 设置展开状态，展开时重新读取主机列表。
pub fn set_open(app: &mut Tern, open: bool) {
	if open {
		app.ssh_hosts.hosts = stencil_net::proof::ssh_config::ssh_hosts(&home_dir());
	}
	app.ssh_hosts.open = open && !super::phone::on(app);
	sync(app);
	app.render();
}

/// 把面板、舞台边距和标签栏按钮同步到当前状态。
///
/// Files 每次同步都会把舞台左边距设成它自己的宽度，所以这里要在那之后
/// 再加上主机面板的宽度。
pub fn sync(app: &mut Tern) {
	if super::phone::on(app) {
		app.ssh_hosts.open = false;
	}
	if app.ssh_hosts.open {
		mount(app);
		let key = (true, app.ssh_hosts.filter.clone(), app.ssh_hosts.hosts.clone());
		if app.ssh_hosts.painted.as_ref() != Some(&key) {
			paint(app);
			app.ssh_hosts.painted = Some(key);
		} else if mounted(app) {
			let root = app.ssh_hosts.root;
			app.ui.toggle_class(root, "on", true);
		}
	} else if mounted(app) {
		let root = app.ssh_hosts.root;
		app.ui.toggle_class(root, "on", false);
		app.ssh_hosts.painted = None;
	}
	let room = if app.ssh_hosts.open { WIDTH } else { 0 };
	apply_room(app, room);
	sync_toggle(app);
}

/// 在焦点窗格右侧打开 `ssh` 到 `alias`。列表保持展开。
pub fn connect(app: &mut Tern, alias: &str) {
	let Some(command) = ssh_command(alias) else {
		return;
	};
	if !app.ssh_hosts.hosts.iter().any(|host| host == alias) {
		return;
	}
	let launch = Launch { command: Some(command), ..Launch::default() };
	let opened = app
		.session
		.focus_id()
		.and_then(|focus| app.session.split_at(focus, Dir::Right, launch.clone()));
	if opened.is_none() {
		let _ = app.session.new_tab_with(launch);
	}
	app.render();
	super::stage::focus_grid(app);
}

/// 主机别名能否安全地交给登录 shell。
pub fn ssh_command(alias: &str) -> Option<String> {
	let alias = alias.trim();
	if alias.is_empty() || alias.starts_with('-') || alias.len() > 253 {
		return None;
	}
	if !alias
		.chars()
		.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '@' | ':'))
	{
		return None;
	}
	Some(format!("ssh -- {alias}"))
}

fn mounted(app: &Tern) -> bool {
	app.ssh_hosts.root != NodeId::default()
}

fn mount(app: &mut Tern) {
	if mounted(app) {
		return;
	}
	let stage = app.stage.root();
	let mut root = NodeId::default();
	let title = stencil_i18n::tr!("core.ssh_hosts.title");
	let hide = stencil_i18n::tr!("core.ssh_hosts.hide");
	let placeholder = stencil_i18n::tr!("core.ssh_hosts.filter");
	let ui = &mut app.ui;
	ui!(retain ui, stage =>
		<nav ref={&mut root} class="sh" aria-label={title.as_ref()}>
			<header class="sh-head">
				<span class="sh-title">{title.as_ref()}</span>
				<button class="icon-btn" title={hide.as_ref()} aria-label={hide.as_ref()}
					on:click={HostAction::Hide}><i:sidebar/></button>
			</header>
			<input class="sh-filter" autocomplete="off" spellcheck="false"
				placeholder={placeholder.as_ref()} aria-label={placeholder.as_ref()}
				on:input={|doc, ev| {
					let text = doc.input_value(ev.current).to_owned();
					doc.emit(ev.current, HostAction::Filter(text));
				}}/>
			<p class="sh-empty"/>
			<div class="sh-list" role="list"/>
		</nav>
	);
	app.ssh_hosts.root = root;
	app.ui.on_action::<HostAction>(root, |doc, action| {
		let action = action.clone();
		super::defer(doc, move |app| match action {
			HostAction::Hide => set_open(app, false),
			HostAction::Connect(alias) => connect(app, &alias),
			HostAction::Filter(text) => {
				app.ssh_hosts.filter = text;
				paint(app);
				app.ssh_hosts.painted = Some((
					app.ssh_hosts.open,
					app.ssh_hosts.filter.clone(),
					app.ssh_hosts.hosts.clone(),
				));
			},
		});
		true
	});
}

fn paint(app: &mut Tern) {
	if !mounted(app) {
		return;
	}
	let root = app.ssh_hosts.root;
	app.ui.toggle_class(root, "on", app.ssh_hosts.open);
	app.ui
		.style(root)
		.var("--sh-w", Length::Px(f32::from(WIDTH)));
	let filter = app.ssh_hosts.filter.to_lowercase();
	let hosts: Vec<String> = app
		.ssh_hosts
		.hosts
		.iter()
		.filter(|host| filter.is_empty() || host.to_lowercase().contains(&filter))
		.cloned()
		.collect();
	let empty = if app.ssh_hosts.hosts.is_empty() {
		stencil_i18n::tr!("core.ssh_hosts.empty").into_owned()
	} else if hosts.is_empty() {
		stencil_i18n::tr!("core.ssh_hosts.no_match").into_owned()
	} else {
		String::new()
	};
	let Some(list) = app
		.ui
		.query_all_in(root, ".sh-list")
		.ok()
		.and_then(|nodes| nodes.into_iter().next())
	else {
		return;
	};
	let kids: Vec<NodeId> = app.ui.children(list).to_vec();
	for kid in kids {
		app.ui.remove(kid);
	}
	let rows = hosts.clone();
	let ui = &mut app.ui;
	// 一次 retain 画完整列表；循环里反复 retain 会只留下最后一行。
	ui!(retain ui, list =>
		<div class="sh-rows">
			for host in rows, key = host.clone() {
				<button class="sh-row" role="listitem" title={host.as_str()}
					on:click={HostAction::Connect(host.clone())}>
					<i:server/><span class="sh-name">{host.as_str()}</span>
				</button>
			}
		</div>
	);
	if let Some(note) = app
		.ui
		.query_all_in(root, ".sh-empty")
		.ok()
		.and_then(|nodes| nodes.into_iter().next())
	{
		app.ui.set_text(note, &empty);
		app.ui.toggle_class(note, "on", !empty.is_empty());
	}
}

fn apply_room(app: &mut Tern, room: u16) {
	let files = super::files::room(app);
	let total = files + f32::from(room);
	// 收起且从未占过宽度时，不要改 Files 已经设好的边距。
	if room == 0 && app.ssh_hosts.room == 0 {
		return;
	}
	if room == app.ssh_hosts.room && (files - app.ssh_hosts.files).abs() < 0.5 {
		return;
	}
	let stage = app.stage.root();
	app.ui.style(stage).set(P::MarginLeft, total);
	for bar in [super::widgets::bar(app), super::tabbar::lead(app)] {
		app.ui.style(bar).var("--ft-room", Length::Px(total));
	}
	if mounted(app) {
		let root = app.ssh_hosts.root;
		app.ui.style(root).var("--sh-files", Length::Px(files));
	}
	app.ssh_hosts.room = room;
	app.ssh_hosts.files = files;
}

fn sync_toggle(app: &mut Tern) {
	let open = app.ssh_hosts.open;
	let bar = super::tabbar::bar(app);
	let Ok(buttons) = app.ui.query_all_in(bar, ".tn-ssh-t") else {
		return;
	};
	let title = toggle_title(open);
	for button in buttons {
		let ui = &mut app.ui;
		ui!(patch ui, button =>
			<button aria-pressed={if open { "true" } else { "false" }} title={title.as_str()}/>
		);
	}
}

/// 开关按钮的提示：动作名和快捷键。
pub fn toggle_title(open: bool) -> String {
	let label = if open {
		stencil_i18n::tr!("core.ssh_hosts.hide")
	} else {
		stencil_i18n::tr!("core.ssh_hosts.show")
	};
	format!("{label}  {}", super::commands::Command::SshHosts.shortcut())
}

#[derive(Clone)]
enum HostAction {
	Hide,
	Connect(String),
	Filter(String),
}

#[cfg(test)]
mod tests {
	use super::ssh_command;

	#[test]
	fn ssh_command_accepts_config_aliases_and_rejects_shell_text() {
		assert_eq!(ssh_command("nas").as_deref(), Some("ssh -- nas"));
		assert_eq!(ssh_command("build-01.local").as_deref(), Some("ssh -- build-01.local"));
		assert_eq!(ssh_command("me@nas").as_deref(), Some("ssh -- me@nas"));
		assert!(ssh_command("nas; reboot").is_none());
		assert!(ssh_command("-oProxyCommand=x").is_none());
		assert!(ssh_command("").is_none());
	}
}
