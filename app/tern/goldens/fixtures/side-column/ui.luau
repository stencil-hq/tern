return {
	mount = function(ui, model)
		for i, project in model.projects do
			local group = "p" .. i
			ui.el(group, "", "section")
			ui.el(group .. "-name", group, "h2")
			ui.text(group .. "-name", project.name)
			for j, thread in project.threads do
				local row = group .. "-" .. j
				ui.el(row, group, "button")
				ui.text(row, thread)
				if i == 1 and j == 1 then
					ui.classes(row, "on")
				end
			end
		end
	end,
}
