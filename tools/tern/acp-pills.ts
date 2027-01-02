// Run from the checkout root with a Tern built from this branch on PATH.
import assert from "node:assert/strict";
import { $ } from "bun";

type Element = { path: string; visible: boolean; rect: [number, number, number, number] };

for (const size of ["900x600", "390x844"]) {
	const out = `target/shots/acp-pills/${size}`;
	await $`tern shot app/tern/goldens/acp-pills.txt --size ${size} --theme both --out ${out}`;
	for (const suffix of ["", "-dark"]) {
		async function layout(name: string) {
			const file = Bun.file(`${out}/acp-pills/${name}${suffix}.layout.json`);
			const { elements }: { elements: Element[] } = await file.json();
			return elements.filter(e => e.visible);
		}
		const marked = await layout("marked");
		const prefix = await layout("start");
		const cleared = await layout("cleared");
		const marks = (els: Element[]) => els.filter(e => e.path.includes(".sf-note-mark"));
		function caret(els: Element[]) {
			const cursor = els.find(e => e.path.endsWith(".sf-caret"));
			assert(cursor, "missing composer caret");
			return cursor.rect;
		}

		// Measure the multibyte prefix with the editor itself. Only the ASCII
		// suffix is monospaced; neither the font size nor CJK widths are fixed.
		const [start] = caret(prefix);
		const [end, y] = caret(marked);
		const cell = (end - start) / "/review $tidy".length;
		assert(cell > 0);
		const pills = marks(marked).sort((a, b) => a.rect[0] - b.rect[0]);
		assert.equal(pills.length, 2);
		for (const [i, token] of ["/review", "$tidy"].entries()) {
			const [x, top, width, height] = pills[i].rect;
			const left = i === 0 ? start : end - token.length * cell;
			assert(Math.abs(x - left) < 1 && Math.abs(width - token.length * cell) < 1, token);
			assert(top <= y + 1 && top + height > y, "mark outside the composer line");
		}
		assert.equal(marks(prefix).length, 0);
		assert(cleared.some(e => e.path.endsWith(".sf-editor.empty")));
		assert.equal(marks(cleared).length, 0);
	}
}
