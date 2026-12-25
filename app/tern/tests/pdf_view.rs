//! Opening a PDF file in Tern mounts the native GPU PDF view (`.ed-pdf`) in
//! `Mode::Pdf` without touching a platform webview (`.ed-ext-page`), renders
//! its page graphics cleanly, and switches to hex and back.

use std::{
	fmt::Write as _,
	path::Path,
	thread,
	time::{Duration, Instant},
};

use stencil_harness::{Session, Viewport};
use stencil_image::{Format, Limits, decode};
use stencil_window::Json;
use tern::view::Tern;

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) -> Option<Json> {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"))
}

/// Builds a PDF with one page per height in points, red on page 1 and blue on
/// the others.
fn pdf_fixture(heights: &[u32]) -> String {
	let pages = heights.len();
	let mut pdf = String::from("%PDF-1.4\n");
	let mut offsets = vec![0usize];
	let mut push_obj = |body: &str| {
		let id = offsets.len();
		offsets.push(pdf.len());
		let _ = writeln!(pdf, "{id} 0 obj\n{body}\nendobj");
	};

	push_obj("<< /Type /Catalog /Pages 2 0 R >>");
	let mut kids = String::new();
	for i in 0..pages {
		let _ = write!(kids, "{} 0 R ", 3 + i * 2);
	}
	push_obj(&format!("<< /Type /Pages /Kids [{kids}] /Count {pages} >>"));
	for (i, height) in heights.iter().enumerate() {
		let contents = 4 + i * 2;
		push_obj(&format!(
			"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 {height}] /Resources << >> /Contents \
			 {contents} 0 R >>"
		));
		let color = if i == 0 {
			"0.85 0.15 0.15"
		} else {
			"0.15 0.35 0.85"
		};
		let stream = format!("{color} rg 40 40 320 220 re f\n");
		push_obj(&format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()));
	}

	let xref_offset = pdf.len();
	let count = offsets.len();
	let _ = writeln!(pdf, "xref\n0 {count}\n0000000000 65535 f ");
	for off in &offsets[1..] {
		let _ = writeln!(pdf, "{off:010} 00000 n ");
	}
	let _ =
		writeln!(pdf, "trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF");
	pdf
}

/// How many elements `selector` matches.
fn count(session: &mut Session<Tern>, selector: &str) -> usize {
	let dump = run(session, &format!("dump {selector}")).expect("dump");
	dump["elements"].as_array().map_or(0, Vec::len)
}

/// Opens an on-disk fixture in the native file block.
fn open_pdf(dir: &Path, heights: &[u32]) -> Session<Tern> {
	let pdf_path = dir.join("multi-page.pdf");
	std::fs::write(&pdf_path, pdf_fixture(heights)).expect("write pdf");
	let out_dir = dir.join("shots");

	let args = vec![String::from("--dir"), dir.to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 1100.0, height: 800.0, scale: 1.0 };
	session
		.open("pdf-view", out_dir, viewport, false, "")
		.expect("tern boots");

	let pdf_str = pdf_path.to_string_lossy();
	let open_cmd = format!("file open {pdf_str:?} tab");
	for line in ["ready", &open_cmd, "file wait", "wait 200"] {
		run(&mut session, line);
	}
	session
}

#[test]
fn pdf_reload_preserves_reading_position() {
	let dir = tempfile::tempdir().expect("tempdir");
	let mut session = open_pdf(dir.path(), &[300; 3]);
	let page = |session: &mut Session<Tern>| {
		run(session, "tree .ed-pdf-page").expect("page readout")["nodes"][0]["text"].take()
	};
	let rewrite = |session: &mut Session<Tern>, heights: &[u32]| {
		let pages = heights.len();
		run(session, &format!("file disk {:?}", pdf_fixture(heights)));
		// The file watcher and PDF parser both run independently of app time.
		let deadline = Instant::now() + Duration::from_secs(5);
		let total = format!(" / {pages}");
		loop {
			run(session, "wait 50");
			let readout = page(session);
			if readout.as_str().is_some_and(|text| text.ends_with(&total)) {
				run(session, "file wait");
				break;
			}
			assert!(Instant::now() < deadline, "PDF did not reload to {pages} pages: {readout}");
			thread::sleep(Duration::from_millis(10));
		}
	};
	let canvas_y = |session: &mut Session<Tern>| {
		run(session, "dump .ed-pdf-canvas").expect("page stack")["elements"][0]["rect"][1]
			.as_f64()
			.expect("canvas y")
	};

	let top = canvas_y(&mut session);
	for line in ["hover .ed-pdf-scroll", "wheel 0 1500", "wait 400"] {
		run(&mut session, line);
	}
	assert_eq!(page(&mut session), "3 / 3");
	let before = canvas_y(&mut session);
	assert!(before < top, "the page stack must be scrolled before the rewrite");

	rewrite(&mut session, &[300; 4]);
	assert_eq!(page(&mut session), "3 / 4", "reloaded PDF must keep the current page");
	let after = canvas_y(&mut session);
	assert!((after - before).abs() <= 1.0, "reading position moved: {before} → {after}");

	rewrite(&mut session, &[300, 60]);
	assert_eq!(page(&mut session), "2 / 2", "when the current page is removed, use the last page");
}

#[test]
fn pdf_opens_natively_and_renders_pixels_without_webview() {
	let dir = tempfile::tempdir().expect("tempdir");
	let mut session = open_pdf(dir.path(), &[300; 2]);

	let state = run(&mut session, "state").expect("state replies");
	let blocks = state["file_blocks"].as_array().expect("file_blocks array");
	assert_eq!(blocks.len(), 1, "one file block open: {blocks:?}");
	assert_eq!(blocks[0]["kind"], "pdf", "kind is pdf: {blocks:?}");
	assert_eq!(blocks[0]["mode"], "pdf", "mode is pdf: {blocks:?}");
	assert_eq!(blocks[0]["load"], "ready", "pdf loaded: {blocks:?}");

	let pdf_dump = run(&mut session, "dump .ed-pdf").expect("dump .ed-pdf");
	let pdf_els = pdf_dump["elements"].as_array().expect("elements");
	assert_eq!(pdf_els.len(), 1, "native .ed-pdf view mounted: {pdf_dump}");
	let rect = pdf_els[0]["rect"].as_array().expect("rect");
	let rx = rect[0].as_f64().expect("x").max(0.0) as u32;
	let ry = rect[1].as_f64().expect("y").max(0.0) as u32;
	let rw = rect[2].as_f64().expect("w") as u32;
	let rh = rect[3].as_f64().expect("h") as u32;
	assert!(rw > 200 && rh > 200, "pdf view has layout size: {rect:?}");
	assert_eq!(count(&mut session, ".ed-ext-page"), 0, "no platform webview mounted for pdf");

	// Render a GPU frame and verify the red rectangle from page 1 is drawn
	// inside `.ed-pdf`.
	let shot = run(&mut session, "shot pdf-native").expect("shot replies");
	let png_path = shot["png"].as_str().expect("png path");
	let png_bytes = std::fs::read(png_path).expect("read shot png");
	let bitmap = decode(Format::Png, &png_bytes, Limits::NONE).expect("decode shot png");

	let x0 = rx.min(bitmap.width);
	let y0 = ry.min(bitmap.height);
	let x1 = (rx + rw).min(bitmap.width);
	let y1 = (ry + rh).min(bitmap.height);
	let mut red_pixels = 0usize;
	let mut light_pixels = 0usize;
	for y in y0..y1 {
		for x in x0..x1 {
			let [r, g, b, _] = bitmap.pixel(x, y).0;
			if r > 180 && g < 80 && b < 80 {
				red_pixels += 1;
			} else if r > 230 && g > 230 && b > 230 {
				light_pixels += 1;
			}
		}
	}
	assert!(
		red_pixels > 500,
		"expected red rectangle from page 1 inside .ed-pdf ({x0}..{x1}, {y0}..{y1}), saw \
		 {red_pixels} red and {light_pixels} light pixels"
	);
	assert!(
		light_pixels > 500,
		"expected white page margin inside .ed-pdf ({x0}..{x1}, {y0}..{y1}), saw {light_pixels} \
		 light pixels"
	);

	// Switching to hex mode and back to native PDF mode works cleanly.
	for line in ["file mode hex", "file wait", "wait 100"] {
		run(&mut session, line);
	}
	let hex_state = run(&mut session, "state").expect("state replies");
	assert_eq!(hex_state["file_blocks"][0]["mode"], "hex");

	for line in ["file mode pdf", "file wait", "wait 100"] {
		run(&mut session, line);
	}
	let back_state = run(&mut session, "state").expect("state replies");
	assert_eq!(back_state["file_blocks"][0]["mode"], "pdf");
	assert_eq!(
		count(&mut session, ".ed-ext-page"),
		0,
		"still no platform webview after mode switch"
	);
}
