local tern = require("tern")

tern.ui.mount("projects", {
	slot = "sidebar.column",
	model = {
		projects = {
			{ name = "tern", threads = { "Side column for plugins", "Fix the flaky resize test", "Release notes" } },
			{ name = "stencil", threads = { "Glass on small pills", "Text shaping cache" } },
			{ name = "website", threads = { "Download page" } },
		},
	},
})
