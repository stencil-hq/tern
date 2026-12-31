
// Text over an opaque backing with ClearType glyphs (11) among it
// (`Pipe::TextLcd`, Windows): each channel blends over by its own coverage,
// the second blend source. A8 and color glyphs among them blend as `fs_text`
// does. The module it follows enables `dual_source_blending`.

struct TextLcdOut {
	@location(0) @blend_src(0) ink: vec4f,
	// The coverage of each channel, times the ink's alpha.
	@location(0) @blend_src(1) cover: vec4f,
}

@fragment
fn fs_text_lcd(in: VOut) -> TextLcdOut {
	let pr = prims.at[in.idx];
	let clip = prim_clip(pr, in.p);
	// ClearType and color glyphs lie in the RGBA atlas.
	let texel = atlas_texel(pr, pixel_center(in.p), pr.kind == 3u || pr.kind == 11u);
	if pr.kind == 11u {
		let cover = texel.rgb * clip;
		return TextLcdOut(vec4f(pr.color.rgb * cover, 0.0), vec4f(cover * pr.color.a, 0.0));
	}
	let ink = select(pr.color * texel.r, texel * pr.color.a, pr.kind == 3u) * clip;
	return TextLcdOut(ink, vec4f(ink.a));
}
