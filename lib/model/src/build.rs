//! [`build`]: a parsed mesh as the GPU model a [`crate::ModelStage`] draws.

use std::sync::Arc;

use bevy_mikktspace::{Geometry, StdOps, TangentSpace};
use stencil_color::{Rgba, Rgba8, css};
use stencil_gfx::{ImageData, ImageFormat};
use stencil_hash::HashMap;
use stencil_math::{Affine2, Vec2, Vec3, Vec4};
use stencil_mesh::{
	AlphaMode, Blend, Channel, Environment, Light, LightKind, Map, MapSource, Material, Mesh, Pbr,
	Pixels, Primitive, Slot, Wrap,
	vrml::{Patch, Pose},
};

use crate::model::{
	Model, ModelAlpha, ModelBackground, ModelChannel, ModelFog, ModelLight, ModelLightKind,
	ModelLighting, ModelMap, ModelMaterial, ModelPart, ModelPbr, ModelSlot, ModelState, ModelVertex,
	ModelWrap, Topology,
};

/// Colors of undefined materials (a `usemtl` whose library is missing or
/// never named one), in first-use order, when a model has several: mid-tones
/// that read on light and dark pages alike.
const HUES: [u32; 8] =
	[0x5b8def, 0xe8915b, 0x59b88c, 0xd46a8c, 0x9b7fe0, 0xd9b84a, 0x4fb3c4, 0xb5835a];

/// Highlight of materials that name none: a faint sheen, so shapes read.
const SHEEN: Rgba = Rgba::new(0.12, 0.12, 0.12, 1.0);

/// Blinn-Phong exponent of materials that name none.
const SHININESS: f32 = 24.0;

/// Opaque white: the diffuse a map shows its own colors over.
const WHITE: Rgba = Rgba::new(1.0, 1.0, 1.0, 1.0);

/// Longest side and most pixels [`Texture::decode`] reads.
const DECODE_LIMITS: stencil_image::Limits =
	stencil_image::Limits { side: 32_768, pixels: 100_000_000 };

/// A decoded map image ready for [`build`].
///
/// It holds its premultiplied pixels (shared:
/// cloning is cheap, and maps naming one image share one GPU texture) and
/// the channels its image has, which [`Blend::Vrml`] composition and the
/// opacity map's default channel depend on.
#[derive(Clone, Debug)]
pub struct Texture {
	/// Premultiplied RGBA (or A8 coverage).
	pub image:      Arc<ImageData>,
	/// 1 intensity, 2 intensity and alpha, 3 RGB, 4 RGBA.
	pub components: u8,
}

impl Texture {
	/// A decoded image file (premultiplied), its channels told by its
	/// pixels: intensity when every pixel is gray (r = g = b), with alpha
	/// when any is not opaque.
	pub fn new(image: ImageData) -> Self {
		let (gray, alpha) = match image.format {
			ImageFormat::Rgba8Premul => image
				.bytes
				.as_chunks::<4>()
				.0
				.iter()
				.fold((true, false), |(gray, alpha), p| {
					(gray && p[0] == p[1] && p[1] == p[2], alpha || p[3] < 255)
				}),
			// White at its coverage.
			ImageFormat::A8 => (true, image.bytes.iter().any(|&a| a < 255)),
		};
		let components = match (gray, alpha) {
			(true, false) => 1,
			(true, true) => 2,
			(false, false) => 3,
			(false, true) => 4,
		};
		Self { image: Arc::new(image), components }
	}

	/// An image the model file embeds, premultiplied; None when its pixels
	/// do not fill its size.
	pub fn embedded(pixels: &Pixels) -> Option<Self> {
		let area = pixels.width as usize * pixels.height as usize;
		if area == 0 || pixels.rgba.len() != area {
			return None;
		}
		let bytes = pixels
			.rgba
			.iter()
			.flat_map(|px| px.premultiply().0)
			.collect();
		let image = ImageData {
			width: pixels.width,
			height: pixels.height,
			format: ImageFormat::Rgba8Premul,
			bytes,
		};
		Some(Self { image: Arc::new(image), components: pixels.components.clamp(1, 4) })
	}

	/// An image file's `bytes` decoded premultiplied, halved until neither
	/// side exceeds `max_px`. Its channels come from the file's stored color
	/// model ([`stencil_image::components`]), by its pixels only when the
	/// headers do not say. Its format is sniffed, else told by `name` (the
	/// path or URI the model gives, `tex\wood.TGA`, `data:image/x-tga;…`, or
	/// a bare MIME type `image/ktx2`) for formats without a signature.
	///
	/// # Errors
	/// The bytes are not an image this reads, or decoding fails (the
	/// message says why).
	pub fn decode(bytes: &[u8], name: &str, max_px: u32) -> Result<Self, String> {
		let _span = tracing::debug_span!("model_texture", bytes = bytes.len()).entered();
		let format = stencil_image::Format::sniff(bytes)
			.or_else(|| {
				stencil_filetype::FileType::from_resource_name(name)
					.and_then(stencil_image::Format::from_file_type)
			})
			.ok_or_else(|| stencil_i18n::tr!("texture.unrecognized_image").into_owned())?;
		let bitmap =
			stencil_image::decode(format, bytes, DECODE_LIMITS).map_err(|e| e.to_string())?;
		let mut bitmap = bitmap.premultiply();
		while bitmap.width.max(bitmap.height) > max_px.max(1) {
			bitmap = stencil_image::halve(&bitmap);
		}
		let image = ImageData {
			width:  bitmap.width,
			height: bitmap.height,
			format: ImageFormat::Rgba8Premul,
			bytes:  bytemuck::allocation::cast_vec(bitmap.pixels),
		};
		Ok(match stencil_image::components(format, bytes) {
			Some(components) => Self { image: Arc::new(image), components },
			None => Self::new(image),
		})
	}
}

/// The decoded images of a mesh's maps for [`build`], by material and slot
/// or by the url a map names. One [`Texture`] may serve any number of maps.
#[derive(Clone, Debug, Default)]
pub struct Textures {
	by_map:  HashMap<(usize, Slot), Texture>,
	by_file: HashMap<String, Texture>,
}

impl Textures {
	/// Sets the image of `mesh.materials[material]`'s map in `slot`.
	pub fn insert(&mut self, material: usize, slot: Slot, texture: Texture) {
		self.by_map.insert((material, slot), texture);
	}

	/// The image of `material`'s map in `slot`, when it loaded.
	pub fn get(&self, material: usize, slot: Slot) -> Option<&Texture> {
		self.by_map.get(&(material, slot))
	}

	/// Sets the image of the file `url` (as a [`MapSource::Files`] list
	/// writes it): every map naming it, material maps without an image by
	/// material and slot and VRML `Background` panoramas, shows it. A VRML
	/// scene's images go here: urls stay put when its mesh is derived again
	/// and material indices move.
	pub fn insert_file(&mut self, url: &str, texture: Texture) {
		self.by_file.insert(url.to_owned(), texture);
	}

	/// The image of the file `url`, when it loaded.
	pub fn file(&self, url: &str) -> Option<&Texture> {
		self.by_file.get(url)
	}

	/// The image of `map` (of material `material`, in `slot`): by material
	/// and slot, else by the first of its urls that has one.
	fn of(&self, material: usize, slot: Slot, map: &Map) -> Option<&Texture> {
		self.get(material, slot).or_else(|| self.named(map))
	}

	/// The image of the first of `map`'s urls that has one.
	fn named(&self, map: &Map) -> Option<&Texture> {
		match &map.source {
			MapSource::Files(urls) => urls.iter().find_map(|url| self.file(url)),
			MapSource::Pixels(_) | MapSource::Encoded { .. } => None,
		}
	}
}

/// A map's image in the model: its index in the model's textures and its
/// channel count.
#[derive(Clone, Copy, Debug)]
struct Loaded {
	texture:    u32,
	components: u8,
}

/// The model's textures, each image once.
#[derive(Default)]
struct Images {
	list:     Vec<Arc<ImageData>>,
	/// Index by image address.
	by_image: HashMap<usize, u32>,
	/// Embedded images built so far, by pixels address (None: unusable).
	embedded: HashMap<usize, Option<Loaded>>,
}

impl Images {
	/// `texture`'s image in the model.
	fn intern(&mut self, texture: &Texture) -> Loaded {
		let next = u32::try_from(self.list.len()).unwrap_or(u32::MAX);
		let at = *self
			.by_image
			.entry(Arc::as_ptr(&texture.image).addr())
			.or_insert_with(|| {
				self.list.push(Arc::clone(&texture.image));
				next
			});
		Loaded { texture: at, components: texture.components }
	}

	/// The image `map` embeds, built once per pixels; None for maps naming
	/// files.
	fn embedded(&mut self, map: &Map) -> Option<Loaded> {
		let MapSource::Pixels(pixels) = &map.source else {
			return None;
		};
		let key = Arc::as_ptr(pixels).addr();
		if let Some(&loaded) = self.embedded.get(&key) {
			return loaded;
		}
		let loaded = Texture::embedded(pixels).map(|t| self.intern(&t));
		self.embedded.insert(key, loaded);
		loaded
	}
}

/// The GPU model of `mesh`. `textures` holds the decoded images of the
/// materials' maps that loaded; maps the file embeds
/// ([`MapSource::Pixels`]) need none: they are built here (once per image).
///
/// Undefined materials of a mesh with several take a color: a CSS color name
/// (`usemtl red`) gives that color, anything else the next of a fixed hue
/// cycle. A lone undefined material, and primitives outside any material,
/// take the stage's base color.
///
/// A loaded map keeps its [`stencil_mesh::Map`] options for the GPU to
/// apply per map: its transform (`R(rotation) · (uv ∘ scale) + offset`,
/// then the flip to the textures' top-left origin), texture coordinate set,
/// wrap and channel (the slot's default when unnamed: red occlusion, blue
/// metalness, green roughness, luminance height, the opacity map's alpha
/// when its image has any, else its luminance). [`Blend::Vrml`] diffuse
/// maps compose as VRML97 says: RGB(A) images replace the diffuse and the
/// vertex colors, intensity images modulate them, and images with alpha
/// replace the material's opacity. Parts without texture coordinates
/// ([`stencil_mesh::Part::mapped`] false) draw their material without its
/// maps. Normal-mapped triangles of a mesh without tangents get `MikkTSpace`
/// ones (vertices whose corners need different tangents split).
///
/// Vertices hang from their [`Mesh::nodes`] rig node, the model placed by
/// the rig at load ([`Model::with_nodes`]). A VRML scene (one with a
/// [`Mesh::navigation`]) draws under VRML97's lighting with its own lights
/// (each material lit by the unscoped lights and the scoped ones of its
/// parts' [`Mesh::scopes`] entry: a material shared across scopes is drawn
/// as one copy per scope), fog and background (opaque black without a
/// `Background`, panoramas from the images [`Textures::insert_file`] holds
/// for their urls); its specular exponents go to the GPU as written (0
/// included) and its lines and points are opaque. Other formats draw under
/// the studio, on a transparent backdrop.
pub fn build(mesh: &Mesh, textures: &Textures) -> Built {
	let _span = tracing::trace_span!("model_build", vertices = mesh.positions.len()).entered();
	let vrml = mesh.navigation.is_some() || mesh.environment.lighting.is_some();
	let nodes = mesh.nodes.as_deref();
	let mut vertices: Vec<ModelVertex> = (0..mesh.positions.len())
		.map(|at| ModelVertex {
			position: mesh.positions[at],
			normal:   mesh.normals.get(at).copied().unwrap_or_default(),
			uv:       attribute(mesh.uvs.as_deref(), at),
			uv1:      attribute(mesh.uvs1.as_deref(), at),
			tangent:  attribute(mesh.tangents.as_deref(), at).to_array(),
			color:    mesh
				.colors
				.as_ref()
				.and_then(|colors| colors.get(at).copied())
				.unwrap_or(Rgba8::new(255, 255, 255, 255)),
			node:     attribute(nodes, at),
		})
		.collect();
	let several = mesh.materials.len() > 1;
	let mut images = Images::default();
	let mut hues = 0;
	let masks = masks(mesh);
	let mut look = Look {
		vrml,
		copies: Vec::with_capacity(mesh.materials.len()),
		loaded: Vec::with_capacity(mesh.materials.len()),
		fallbacks: Vec::with_capacity(mesh.materials.len()),
		masks,
		panoramas: HashMap::default(),
	};
	let mut materials: Vec<ModelMaterial> = Vec::with_capacity(mesh.materials.len() + 1);
	for (at, m) in mesh.materials.iter().enumerate() {
		let loaded = ModelSlot::ALL.map(|slot| {
			let map = m.map(source(slot))?;
			match textures.of(at, source(slot), map) {
				Some(texture) => Some(images.intern(texture)),
				None => images.embedded(map),
			}
		});
		let fallback = (!m.defined && several).then(|| {
			named(&m.name).unwrap_or_else(|| {
				hues += 1;
				Rgba::from_u32(HUES[(hues - 1) % HUES.len()])
			})
		});
		let gpu = u32::try_from(at).unwrap_or(u32::MAX);
		let base = Variant { gpu, maps: true, scope: 0, wire: false };
		look.copies.push(vec![base]);
		look.loaded.push(loaded);
		look.fallbacks.push(fallback);
		materials.push(look.material(at, m, base));
	}
	// Primitives outside any material share one plain material at the end.
	let plain = u32::try_from(materials.len()).unwrap_or(u32::MAX);
	materials.push(look.plain(0, false));
	// Copies of materials drawn without their maps (parts lacking texture
	// coordinates), lit by another scope's lights, or drawing lines and
	// points, made when a part needs one.
	let mut variants: HashMap<(Option<usize>, bool, u32, bool), u32> = HashMap::default();
	let mut parts = Vec::with_capacity(mesh.parts.len());
	let mut indices = Vec::with_capacity(mesh.indices.len());
	for part in &mesh.parts {
		// Parts can share a run in the mesh, even with different normal-map
		// coordinate sets. Give each its own corners for tangents to repoint.
		let Some(run) = mesh
			.indices
			.get(part.range.start as usize..part.range.end as usize)
		else {
			continue;
		};
		let first = indices.len() as u32;
		let Some(last) = first.checked_add(part.range.end - part.range.start) else {
			break;
		};
		indices.extend_from_slice(run);
		let source = part.material.filter(|&m| m < mesh.materials.len());
		let maps =
			source.is_none_or(|m| part.mapped || materials[m].maps.iter().all(Option::is_none));
		let scope = if (part.scope as usize) < look.masks.len() {
			part.scope
		} else {
			0
		};
		let wire = vrml && part.primitive != Primitive::Triangles;
		let gpu = match source {
			_ if !maps || scope != 0 || wire => *variants
				.entry((source, maps, scope, wire))
				.or_insert_with(|| {
					let gpu = u32::try_from(materials.len()).unwrap_or(u32::MAX);
					let copy = Variant { gpu, maps, scope, wire };
					materials.push(match source {
						Some(m) => {
							look.copies[m].push(copy);
							look.material(m, &mesh.materials[m], copy)
						},
						None => look.plain(scope, wire),
					});
					gpu
				}),
			Some(m) => u32::try_from(m).unwrap_or(u32::MAX),
			None => plain,
		};
		parts.push(ModelPart {
			topology: match part.primitive {
				Primitive::Triangles => Topology::Triangles,
				Primitive::Lines => Topology::Lines,
				Primitive::Points => Topology::Points,
			},
			range:    first..last,
			material: gpu,
		});
	}
	// Every Background's panoramas, so a later binding shows its faces.
	let faces = mesh.environment.background.iter().map(|b| &b.faces);
	for face in faces.chain(&mesh.backgrounds).flatten().flatten() {
		let MapSource::Files(urls) = &face.source else {
			continue;
		};
		for url in urls {
			if let Some(texture) = textures.file(url)
				&& !look.panoramas.contains_key(url)
			{
				let at = images.intern(texture).texture;
				look.panoramas.insert(url.clone(), at);
			}
		}
	}
	if mesh.tangents.is_none() {
		tangents(&mut vertices, &mut indices, &parts, &materials);
	}
	let mut model = Model::new(vertices, indices, parts, materials, images.list);
	if !mesh.rig.is_empty() {
		model = model.with_nodes(mesh.rig.iter().map(|n| n.matrix).collect());
	}
	let (lighting, fog, background) = look.environment(&mesh.environment);
	let state = ModelState { lighting, fog, background, ..ModelState::default() };
	Built { model: Arc::new(model), dropped: state.lighting.dropped(), state: Arc::new(state), look }
}

/// A mesh built for the GPU ([`build`]): the model, what it draws under at
/// load, and how a VRML scene's later poses reach it.
#[derive(Clone, Debug)]
pub struct Built {
	/// The GPU model.
	pub model:   Arc<Model>,
	/// What it draws under at load: the studio for most formats; a VRML
	/// scene's lights, fog and backdrop.
	pub state:   Arc<ModelState>,
	/// How many of a VRML scene's lights do not shine: those past
	/// [`crate::MAX_MODEL_LIGHTS`], headlight included.
	pub dropped: usize,
	/// How pose values map onto the model.
	look:        Look,
}

impl Built {
	/// The state `pose` (of the scene this was built from) draws under,
	/// numbered `version`; `vertices` are the vertex edits in force
	/// ([`Self::patch`]).
	pub(super) fn state(
		&self,
		pose: &Pose,
		vertices: Vec<(u32, Vec<ModelVertex>)>,
		version: u64,
	) -> ModelState {
		let (lighting, fog, background) = self.look.environment(&pose.environment);
		let materials = pose
			.materials
			.iter()
			.filter(|(at, _)| *at < self.look.copies.len())
			.flat_map(|(at, m)| {
				self.look.copies[*at]
					.iter()
					.map(|&copy| (copy.gpu, self.look.material(*at, m, copy)))
			})
			.collect();
		ModelState {
			version,
			nodes: pose.nodes.clone(),
			materials,
			vertices,
			lighting,
			fog,
			background,
		}
	}

	/// `patch`'s vertices as the model's, the rest of each vertex (node,
	/// second coordinates, tangent) kept; None past the model's vertices.
	pub(super) fn patch(&self, patch: &Patch) -> Option<(u32, Vec<ModelVertex>)> {
		let first = patch.first as usize;
		let old = self
			.model
			.vertices()
			.get(first..first.checked_add(patch.positions.len())?)?;
		let vertices = old
			.iter()
			.enumerate()
			.map(|(k, v)| ModelVertex {
				position: patch.positions[k],
				normal: patch.normals.get(k).copied().unwrap_or(v.normal),
				color: patch
					.colors
					.as_ref()
					.and_then(|c| c.get(k).copied())
					.unwrap_or(v.color),
				uv: patch
					.uvs
					.as_ref()
					.and_then(|u| u.get(k).copied())
					.unwrap_or(v.uv),
				..*v
			})
			.collect();
		Some((patch.first, vertices))
	}
}

/// One GPU material drawing a mesh material.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Variant {
	/// Its index in the model.
	gpu:   u32,
	/// It draws the material's maps (its parts have texture coordinates).
	maps:  bool,
	/// The [`Mesh::scopes`] entry whose lights light it.
	scope: u32,
	/// It draws VRML lines or points: opaque.
	wire:  bool,
}

/// How a scene's values become GPU materials and state.
#[derive(Clone, Debug, Default)]
struct Look {
	/// A VRML scene: VRML97 lighting, a black sky without a background,
	/// exponents as written, opaque lines and points.
	vrml:      bool,
	/// Per mesh material: the GPU materials drawing it.
	copies:    Vec<Vec<Variant>>,
	/// Per mesh material: its maps' images, in [`ModelSlot::ALL`] order.
	loaded:    Vec<[Option<Loaded>; 9]>,
	/// Per mesh material: its color when the file never defined it.
	fallbacks: Vec<Option<Rgba>>,
	/// Per [`Mesh::scopes`] entry: the lights of its parts' materials.
	masks:     Vec<[u32; 4]>,
	/// Panorama images by url.
	panoramas: HashMap<String, u32>,
}

impl Look {
	/// GPU material `copy` of mesh material `at`, whose values are `m`.
	fn material(&self, at: usize, m: &Material, copy: Variant) -> ModelMaterial {
		let loaded = if copy.maps {
			self.loaded.get(at).unwrap_or(&[None; 9])
		} else {
			&[None; 9]
		};
		let fallback = self.fallbacks.get(at).copied().flatten();
		self.finish(material(m, loaded, fallback, self.vrml), copy.scope, copy.wire)
	}

	/// The material of primitives outside any, lit by `scope`'s lights.
	fn plain(&self, scope: u32, wire: bool) -> ModelMaterial {
		let plain =
			ModelMaterial { specular: SHEEN, shininess: SHININESS, ..ModelMaterial::default() };
		self.finish(plain, scope, wire)
	}

	/// `m` lit by `scope`'s lights; opaque for lines and points.
	fn finish(&self, mut m: ModelMaterial, scope: u32, wire: bool) -> ModelMaterial {
		if let Some(&mask) = self.masks.get(scope as usize) {
			m.lights = mask;
		}
		if wire {
			m.opacity = 1.0;
			if m.alpha == ModelAlpha::Blend {
				m.alpha = ModelAlpha::Auto;
			}
		}
		m
	}

	/// The lighting, fog and backdrop `environment` gives.
	fn environment(
		&self,
		environment: &Environment,
	) -> (ModelLighting, Option<ModelFog>, Option<ModelBackground>) {
		let lighting = match &environment.lighting {
			Some(l) => ModelLighting::Vrml {
				lights:    l.lights.iter().map(model_light).collect(),
				headlight: l.headlight,
			},
			None => ModelLighting::Studio,
		};
		let fog = environment.fog.map(|f| ModelFog {
			color:       f.color,
			exponential: f.exponential,
			range:       f.range,
			frame:       f.frame,
		});
		let background = match &environment.background {
			Some(b) => Some(ModelBackground {
				sky_colors:    b.sky_colors.clone(),
				sky_angles:    b.sky_angles.clone(),
				ground_colors: b.ground_colors.clone(),
				ground_angles: b.ground_angles.clone(),
				faces:         b.faces.each_ref().map(|face| self.panorama(face.as_ref()?)),
				rotation:      b.rotation,
			}),
			None => self.vrml.then(ModelBackground::default),
		};
		(lighting, fog, background)
	}

	/// The model texture of the first of `face`'s urls that loaded.
	fn panorama(&self, face: &Map) -> Option<u32> {
		match &face.source {
			MapSource::Files(urls) => urls.iter().find_map(|url| self.panoramas.get(url).copied()),
			MapSource::Pixels(_) | MapSource::Encoded { .. } => None,
		}
	}
}

/// Per [`Mesh::scopes`] entry: the GPU lights mask of its parts (every
/// unscoped light, and the scoped ones it lists); one all-lights mask when
/// the mesh brings no lights.
fn masks(mesh: &Mesh) -> Vec<[u32; 4]> {
	let Some(lighting) = &mesh.environment.lighting else {
		return vec![[u32::MAX; 4]];
	};
	let set = |mask: &mut [u32; 4], light: usize| {
		if light < 128 {
			mask[light / 32] |= 1 << (light % 32);
		}
	};
	let mut unscoped = [0; 4];
	for (at, light) in lighting.lights.iter().enumerate() {
		if !light.scoped {
			set(&mut unscoped, at);
		}
	}
	let mut masks = vec![unscoped];
	for scope in mesh.scopes.iter().skip(1) {
		let mut mask = unscoped;
		for &light in scope {
			set(&mut mask, light as usize);
		}
		masks.push(mask);
	}
	masks
}

/// The GPU light of `light`.
const fn model_light(light: &Light) -> ModelLight {
	ModelLight {
		color:     light.color,
		intensity: light.intensity,
		ambient:   light.ambient,
		kind:      match light.kind {
			LightKind::Directional { direction } => ModelLightKind::Directional { direction },
			LightKind::Point { position, radius, attenuation } => {
				ModelLightKind::Point { position, radius, attenuation }
			},
			LightKind::Spot { position, radius, attenuation, direction, beam, cutoff } => {
				ModelLightKind::Spot { position, radius, attenuation, direction, beam, cutoff }
			},
		},
		frame:     light.frame,
	}
}

/// Vertex `at`'s value of a per-vertex attribute, zero without one.
fn attribute<T: Copy + Default>(values: Option<&[T]>, at: usize) -> T {
	values.and_then(|v| v.get(at).copied()).unwrap_or_default()
}

/// The triangles of normal-mapped parts, as `MikkTSpace` reads them.
struct Faces<'a> {
	vertices:  &'a [ModelVertex],
	indices:   &'a [u32],
	/// Index offset of each triangle in this coordinate set.
	spans:     Vec<usize>,
	second_uv: bool,
	/// Per face corner: the tangent generated (zero: none).
	out:       Vec<Vec4>,
}

impl Faces<'_> {
	fn vertex(&self, face: usize, corner: usize) -> &ModelVertex {
		let start = self.spans[face];
		&self.vertices[self.indices[start + corner] as usize]
	}
}

impl Geometry<StdOps> for Faces<'_> {
	fn num_faces(&self) -> usize {
		self.spans.len()
	}

	fn num_vertices_of_face(&self, _face: usize) -> usize {
		3
	}

	fn position(&self, face: usize, vert: usize) -> [f32; 3] {
		self.vertex(face, vert).position.to_array()
	}

	fn normal(&self, face: usize, vert: usize) -> [f32; 3] {
		let n = self.vertex(face, vert).normal;
		if n != Vec3::ZERO {
			return n.to_array();
		}
		// Flat shading: the face's own normal, as the shader takes it.
		let [a, b, c] = [0, 1, 2].map(|k| self.vertex(face, k).position);
		let n = (b - a).cross(c - a);
		if n.length() > 0.0 && n.is_finite() {
			n.normalize().to_array()
		} else {
			[0.0; 3]
		}
	}

	fn tex_coord(&self, face: usize, vert: usize) -> [f32; 2] {
		let v = self.vertex(face, vert);
		if self.second_uv {
			v.uv1.to_array()
		} else {
			v.uv.to_array()
		}
	}

	fn set_tangent(&mut self, tangent: Option<TangentSpace>, face: usize, vert: usize) {
		if let Some(slot) = self.out.get_mut(face * 3 + vert) {
			*slot = tangent.map_or_default(|t| Vec4::from(t.tangent_encoded()));
		}
	}
}

/// Gives the triangles of parts whose material has a normal map `MikkTSpace`
/// tangents (of the coordinate set the map reads), splitting a vertex (and
/// repointing `indices`) when its corners need different ones.
fn tangents(
	vertices: &mut Vec<ModelVertex>,
	indices: &mut [u32],
	parts: &[ModelPart],
	materials: &[ModelMaterial],
) {
	let mut sets = [Vec::new(), Vec::new()];
	for part in parts.iter().filter(|p| p.topology == Topology::Triangles) {
		let Some(map) = materials
			.get(part.material as usize)
			.and_then(|m| m.map(ModelSlot::Normal))
		else {
			continue;
		};
		let start = part.range.start as usize;
		let run = &indices[start..part.range.end as usize];
		for (k, tri) in run.as_chunks::<3>().0.iter().enumerate() {
			if tri.iter().all(|&i| (i as usize) < vertices.len()) {
				sets[usize::from(map.uv_set != 0)].push(start + 3 * k);
			}
		}
	}
	if sets.iter().all(Vec::is_empty) {
		return;
	}
	let mut assigned = vec![false; vertices.len()];
	let mut copies: HashMap<(u32, [u32; 4]), u32> = HashMap::default();
	// Even coincident UVs on a shared edge must not weld two different maps.
	for (set, faces) in sets.into_iter().enumerate() {
		if faces.is_empty() {
			continue;
		}
		let _span = tracing::debug_span!("model_tangents", faces = faces.len()).entered();
		let mut geometry = Faces {
			vertices:  &vertices[..],
			indices:   &indices[..],
			out:       vec![Vec4::ZERO; faces.len() * 3],
			spans:     faces,
			second_uv: set != 0,
		};
		if let Err(e) = bevy_mikktspace::generate_tangents::<_, StdOps>(&mut geometry) {
			tracing::debug!(error = %e, "tangent generation failed");
			continue;
		}
		let Faces { spans: faces, out, .. } = geometry;
		for (face, &start) in faces.iter().enumerate() {
			for corner in 0..3 {
				let tangent = out[face * 3 + corner].to_array();
				let at = indices[start + corner];
				let v = at as usize;
				if !assigned[v] {
					assigned[v] = true;
					vertices[v].tangent = tangent;
				} else if vertices[v].tangent != tangent {
					let Ok(next) = u32::try_from(vertices.len()) else {
						continue;
					};
					indices[start + corner] = *copies
						.entry((at, tangent.map(f32::to_bits)))
						.or_insert_with(|| {
							let mut copy = vertices[v];
							copy.tangent = tangent;
							vertices.push(copy);
							next
						});
				}
			}
		}
	}
}

/// The mesh slot gfx `slot` reads: the shared slots line up one to one.
const fn source(slot: ModelSlot) -> Slot {
	match slot {
		ModelSlot::Diffuse => Slot::Diffuse,
		ModelSlot::Normal => Slot::Normal,
		ModelSlot::Bump => Slot::Bump,
		ModelSlot::Emissive => Slot::Emissive,
		ModelSlot::Occlusion => Slot::Occlusion,
		ModelSlot::Metallic => Slot::Metallic,
		ModelSlot::Roughness => Slot::Roughness,
		ModelSlot::Specular => Slot::Specular,
		ModelSlot::Opacity => Slot::Opacity,
	}
}

/// The GPU material of `m`; `loaded` its maps' images by slot (in
/// [`ModelSlot::ALL`] order), `fallback` its color when the file never
/// defined it. A VRML `scene`'s exponent goes as written (VRML97 allows 0);
/// the studio's is at least 1.
fn material(
	m: &Material,
	loaded: &[Option<Loaded>; 9],
	fallback: Option<Rgba>,
	scene: bool,
) -> ModelMaterial {
	let diffuse_map = loaded[0].and(m.diffuse_map.as_ref());
	let vrml = diffuse_map.is_some_and(|map| map.blend == Blend::Vrml);
	let components = loaded[0].map_or_default(|l| l.components);
	// VRML97 Table 4.5: an RGB(A) image replaces the diffuse and the colors.
	let replaces = vrml && components >= 3;
	// Table 4.6: an image with alpha replaces the transparency.
	let alpha = vrml && components.is_multiple_of(2);
	let diffuse = if replaces {
		Some(WHITE)
	} else {
		m.diffuse
			.map(|[r, g, b]| Rgba::new(r, g, b, 1.0))
			.or(fallback)
			// A map shows its own colors unless `Kd` tints it.
			.or_else(|| loaded[0].map(|_| WHITE))
	};
	let specular = match m.specular {
		Some([r, g, b]) => Rgba::new(r, g, b, 1.0),
		None if m.defined => Rgba::TRANSPARENT,
		None => SHEEN,
	};
	let mut maps = [None; 9];
	for (slot, out) in ModelSlot::ALL.into_iter().zip(&mut maps) {
		if let (Some(map), Some(l)) = (m.map(source(slot)), loaded[slot.index()]) {
			*out = Some(model_map(map, l.texture, channel(slot, map, l.components)));
		}
	}
	// An emission map without a color glows white.
	let emissive = m
		.emissive
		.or_else(|| maps[ModelSlot::Emissive.index()].map(|_| [1.0; 3]));
	ModelMaterial {
		diffuse,
		specular,
		shininess: match m.shininess.unwrap_or(SHININESS) {
			s if scene => s.max(0.0),
			s => s.max(1.0),
		},
		opacity: if alpha {
			1.0
		} else {
			m.opacity.clamp(0.0, 1.0)
		},
		vertex_colors: !replaces,
		one_sided: m.one_sided,
		emissive: emissive.map_or(Rgba::TRANSPARENT, |[r, g, b]| Rgba::new(r, g, b, 1.0)),
		unlit: m.unlit,
		alpha: match m.alpha_mode {
			AlphaMode::Auto => ModelAlpha::Auto,
			AlphaMode::Opaque => ModelAlpha::Opaque,
			AlphaMode::Mask(cutoff) => ModelAlpha::Mask(cutoff),
			AlphaMode::Blend => ModelAlpha::Blend,
		},
		pbr: m.pbr.as_ref().map(pbr),
		maps,
		normal_scale: m.normal_scale,
		bump_scale: m.bump_scale,
		occlusion_strength: m.occlusion_strength,
		ambient: m.ambient,
		lights: [u32::MAX; 4],
	}
}

/// The GPU's metallic-roughness parameters of `p`.
const fn pbr(p: &Pbr) -> ModelPbr {
	ModelPbr {
		metallic:            p.metallic,
		roughness:           p.roughness,
		ior:                 p.ior,
		specular:            p.specular,
		specular_color:      p.specular_color,
		clearcoat:           p.clearcoat,
		clearcoat_roughness: p.clearcoat_roughness,
		transmission:        p.transmission,
		sheen_color:         p.sheen_color,
		sheen_roughness:     p.sheen_roughness,
	}
}

/// `map` over model texture `texture`: its transform from the file's
/// bottom-left coordinates, flipped to the texture's top-left origin.
fn model_map(map: &Map, texture: u32, channel: Option<ModelChannel>) -> ModelMap {
	let (sin, cos) = map.rotation.sin_cos();
	let Vec2 { x: sx, y: sy } = map.scale;
	let Vec2 { x: ox, y: oy } = map.offset;
	ModelMap {
		texture,
		transform: Affine2::from_cols(
			Vec2::new(cos * sx, -sin * sx),
			Vec2::new(-sin * sy, -cos * sy),
			Vec2::new(ox, 1.0 - oy),
		),
		uv_set: map.uv_set.min(1),
		wrap: map.wrap.map(wrap),
		channel,
	}
}

/// The channel `slot`'s `map` reads of an image of `components` channels:
/// the one named, else the slot's default (None: the color).
fn channel(slot: ModelSlot, map: &Map, components: u8) -> Option<ModelChannel> {
	let named = map.channel.map(|c| match c {
		Channel::R => ModelChannel::R,
		Channel::G => ModelChannel::G,
		Channel::B => ModelChannel::B,
		Channel::A => ModelChannel::A,
		Channel::Luminance => ModelChannel::Luminance,
	});
	let default = match slot {
		ModelSlot::Normal => return None,
		ModelSlot::Diffuse | ModelSlot::Emissive | ModelSlot::Specular => return named,
		ModelSlot::Bump => ModelChannel::Luminance,
		ModelSlot::Occlusion => ModelChannel::R,
		ModelSlot::Metallic => ModelChannel::B,
		ModelSlot::Roughness => ModelChannel::G,
		ModelSlot::Opacity if components.is_multiple_of(2) => ModelChannel::A,
		ModelSlot::Opacity => ModelChannel::Luminance,
	};
	Some(named.unwrap_or(default))
}

/// The GPU addressing of a map's wrap.
const fn wrap(wrap: Wrap) -> ModelWrap {
	match wrap {
		Wrap::Repeat => ModelWrap::Repeat,
		Wrap::Clamp => ModelWrap::Clamp,
		Wrap::Once => ModelWrap::Once,
		Wrap::Mirror => ModelWrap::Mirror,
	}
}

/// The color a material named like a CSS color (`red`, `steelblue`) has.
fn named(name: &str) -> Option<Rgba> {
	css::named(name.trim()).map(Rgba::from).or_else(|| {
		// `Red_Paint`, `red.001`: the leading word.
		let word = name.split(|c: char| !c.is_ascii_alphabetic()).next()?;
		css::named(word).map(Rgba::from)
	})
}

#[cfg(test)]
mod tests {
	use std::ops::Range;

	use stencil_color::Rgb8;
	use stencil_mesh::{Files, Format, Input, Part, parse};

	use super::*;

	/// The GPU model [`super::build`] makes of `mesh`.
	fn build(mesh: &Mesh, textures: &Textures) -> Arc<Model> {
		super::build(mesh, textures).model
	}

	/// The diffuse colors of the parts of `model`, by first index.
	fn diffuse(model: &Model) -> Vec<(Range<u32>, Option<Rgba>)> {
		model
			.parts()
			.iter()
			.map(|p| (p.range.clone(), model.materials()[p.material as usize].diffuse))
			.collect()
	}

	/// A premultiplied one-texel texture of `rgba`.
	fn texel(rgba: [u8; 4]) -> Texture {
		Texture::new(ImageData {
			width:  1,
			height: 1,
			format: ImageFormat::Rgba8Premul,
			bytes:  rgba.to_vec(),
		})
	}

	/// `textures` for material 0's diffuse map, then material 1's.
	fn diffuse_maps(textures: impl IntoIterator<Item = Option<Texture>>) -> Textures {
		let mut out = Textures::default();
		for (at, texture) in textures.into_iter().enumerate() {
			if let Some(texture) = texture {
				out.insert(at, Slot::Diffuse, texture);
			}
		}
		out
	}

	fn obj(source: &[u8]) -> Mesh {
		parse(Format::Obj, source, Input::Complete, &Files::default()).expect("parses")
	}

	/// The GPU material part `at` of `model` draws with.
	fn part_material(model: &Model, at: usize) -> &ModelMaterial {
		&model.materials()[model.parts()[at].material as usize]
	}

	/// The texture of the diffuse map of part `at`'s material.
	fn diffuse_texture(model: &Model, at: usize) -> Option<u32> {
		part_material(model, at)
			.map(ModelSlot::Diffuse)
			.map(|m| m.texture)
	}

	#[test]
	fn undefined_materials_take_their_css_name_or_a_hue_and_a_lone_one_the_base() {
		let mesh = obj(b"v 0 0 0\nv 1 0 0\nv 0 1 0\nusemtl red\nf 1 2 3\nusemtl Hull_Mat\nf 3 2 1\n");
		let colors = diffuse(&build(&mesh, &Textures::default()));
		assert_eq!(colors[0].1, Some(Rgba::from(Rgb8::new(255, 0, 0))));
		assert_eq!(colors[1].1, Some(Rgba::from_u32(HUES[0])));

		let mesh = obj(b"v 0 0 0\nv 1 0 0\nv 0 1 0\nusemtl hull\nf 1 2 3\n");
		assert_eq!(diffuse(&build(&mesh, &Textures::default()))[0].1, None);
	}

	#[test]
	fn defined_materials_keep_their_color_and_a_map_shows_untinted() {
		let mesh = obj(
			b"newmtl paint\nKd 0.2 0.4 0.6\nnewmtl decal\nmap_Kd decal.png\n\
			v 0 0 0\nv 1 0 0\nv 0 1 0\nvt 0 0\nvt 1 0\nvt 0 1\n\
			usemtl paint\nf 1/1 2/2 3/3\nusemtl decal\nf 3/3 2/2 1/1\n",
		);
		let model = build(&mesh, &diffuse_maps([None, Some(texel([255; 4]))]));
		let colors = diffuse(&model);
		assert_eq!(colors[0].1, Some(Rgba::new(0.2, 0.4, 0.6, 1.0)));
		assert_eq!(colors[1].1, Some(Rgba::new(1.0, 1.0, 1.0, 1.0)));
		assert_eq!(diffuse_texture(&model, 1), Some(0));
		// Coordinates stay as the file has them; the map's transform flips
		// them to the texture's top-left origin.
		let v = model
			.vertices()
			.iter()
			.find(|v| v.position == Vec3::new(0.0, 1.0, 0.0))
			.expect("vertex");
		assert_eq!(v.uv, Vec2::new(0.0, 1.0));
		let map = part_material(&model, 1)
			.map(ModelSlot::Diffuse)
			.expect("map");
		assert_eq!(
			map.transform,
			Affine2::from_cols(Vec2::new(1.0, 0.0), Vec2::new(0.0, -1.0), Vec2::new(0.0, 1.0))
		);
	}

	/// Two triangles sharing an edge (vertices 1 and 2) in materials `a`
	/// and `b`, with texture coordinates `(x, y)` per vertex.
	fn shared_edge(a: Map, b: Map) -> Mesh {
		let map = |name: &str, map: Map| Material { diffuse_map: Some(map), ..plain(name) };
		Mesh {
			positions: vec![
				Vec3::new(0.0, 0.0, 0.0),
				Vec3::new(1.0, 0.0, 0.0),
				Vec3::new(0.0, 1.0, 0.0),
				Vec3::new(1.0, 1.0, 0.0),
			],
			normals: vec![Vec3::Z; 4],
			uvs: Some(vec![
				Vec2::new(0.0, 0.0),
				Vec2::new(1.0, 0.0),
				Vec2::new(0.0, 1.0),
				Vec2::new(1.0, 1.0),
			]),
			indices: vec![0, 1, 2, 2, 1, 3],
			parts: vec![part(0..3, Some(0), true), part(3..6, Some(1), true)],
			materials: vec![map("a", a), map("b", b)],
			..Mesh::default()
		}
	}

	/// A defined white material named `name`, without a map.
	fn plain(name: &str) -> Material {
		let source =
			format!("newmtl {name}\nKd 1 1 1\nv 0 0 0\nv 1 0 0\nv 0 1 0\nusemtl {name}\nf 1 2 3\n");
		obj(source.as_bytes()).materials[0].clone()
	}

	fn part(range: Range<u32>, material: Option<usize>, mapped: bool) -> Part {
		Part { primitive: Primitive::Triangles, range, material, mapped, scope: 0 }
	}

	#[test]
	fn map_transforms_rotate_scale_and_offset_per_map_without_splitting_vertices() {
		let file = |path: &str| Map::file(path.to_owned());
		let turned = Map {
			scale: Vec2::new(2.0, 3.0),
			rotation: std::f32::consts::FRAC_PI_2,
			offset: Vec2::new(0.25, -0.5),
			uv_set: 1,
			..file("a.png")
		};
		let mesh = shared_edge(turned, file("b.png"));
		let model = build(&mesh, &diffuse_maps([Some(texel([255; 4])), Some(texel([255; 4]))]));
		let map = part_material(&model, 0)
			.map(ModelSlot::Diffuse)
			.expect("map");
		// u' = −3v + 0.25, v' = 2u − 0.5, then v' flipped: 1 − v'.
		let (a, c, d, f) = (
			map.transform.matrix2.x_axis.x,
			map.transform.translation.x,
			map.transform.matrix2.x_axis.y,
			map.transform.translation.y,
		);
		let (b, e) = (map.transform.matrix2.y_axis.x, map.transform.matrix2.y_axis.y);
		let close = |x: f32, y: f32| (x - y).abs() < 1e-6;
		assert!(close(a, 0.0) && close(b, -3.0) && close(c, 0.25), "{:?}", map.transform);
		assert!(close(d, -2.0) && close(e, 0.0) && close(f, 1.5), "{:?}", map.transform);
		assert_eq!(map.uv_set, 1);
		let other = part_material(&model, 1)
			.map(ModelSlot::Diffuse)
			.expect("map");
		assert_eq!(
			other.transform,
			Affine2::from_cols(Vec2::new(1.0, 0.0), Vec2::new(0.0, -1.0), Vec2::new(0.0, 1.0))
		);
		assert_eq!(other.uv_set, 0);
		assert_eq!(model.vertices().len(), 4, "transforms apply on the GPU: nothing splits");
		assert_eq!(model.textures().len(), 2);
	}

	#[test]
	fn textures_route_to_their_slots_sharing_one_image_with_slot_default_channels() {
		let mut m = plain("pbr");
		let file = |path: &str| Some(Map::file(path.to_owned()));
		m.pbr = Some(Pbr { metallic: 0.5, roughness: 0.25, ..Pbr::default() });
		(m.metallic_map, m.roughness_map) = (file("mr.png"), file("mr.png"));
		(m.normal_map, m.occlusion_map) = (file("n.png"), file("ao.png"));
		m.opacity_map = Some(Map { channel: Some(Channel::G), ..Map::file("o.png".to_owned()) });
		m.emissive_map = file("glow.png");
		m.bump_map = file("missing.png");
		let mut gray = plain("gray");
		gray.opacity_map = file("gray.png");
		let mut mesh = shared_edge(Map::file(String::new()), Map::file(String::new()));
		mesh.materials = vec![m, gray];
		let shared = texel([10, 20, 30, 255]);
		let mut textures = Textures::default();
		textures.insert(0, Slot::Metallic, shared.clone());
		textures.insert(0, Slot::Roughness, shared.clone());
		textures.insert(0, Slot::Normal, texel([128, 128, 255, 255]));
		textures.insert(0, Slot::Occlusion, shared);
		textures.insert(0, Slot::Opacity, texel([255; 4]));
		textures.insert(0, Slot::Emissive, texel([255, 0, 0, 255]));
		textures.insert(1, Slot::Opacity, texel([90, 90, 90, 255]));
		let model = build(&mesh, &textures);
		assert_eq!(model.textures().len(), 5, "one image per texture, however many maps");
		let gpu = part_material(&model, 0);
		let read = |slot| gpu.map(slot).map(|m| (m.texture, m.channel));
		let mr = read(ModelSlot::Metallic).expect("metallic").0;
		assert_eq!(read(ModelSlot::Metallic), Some((mr, Some(ModelChannel::B))));
		assert_eq!(read(ModelSlot::Roughness), Some((mr, Some(ModelChannel::G))));
		assert_eq!(read(ModelSlot::Occlusion), Some((mr, Some(ModelChannel::R))));
		assert_eq!(read(ModelSlot::Normal).map(|r| r.1), Some(None));
		assert_eq!(read(ModelSlot::Opacity).map(|r| r.1), Some(Some(ModelChannel::G)));
		assert_eq!(read(ModelSlot::Emissive).map(|r| r.1), Some(None));
		assert_eq!(read(ModelSlot::Bump), None, "a map that did not load is left out");
		assert_eq!(read(ModelSlot::Diffuse), None);
		assert_eq!(gpu.emissive, Rgba::WHITE, "an emission map without a color glows white");
		assert_eq!(gpu.pbr.map(|p| (p.metallic, p.roughness)), Some((0.5, 0.25)));
		// An opacity image without alpha reads its luminance.
		let opacity = part_material(&model, 1).map(ModelSlot::Opacity);
		assert_eq!(opacity.and_then(|m| m.channel), Some(ModelChannel::Luminance));
	}

	#[test]
	fn alpha_modes_and_material_scalars_carry_over() {
		let mut m = plain("cut");
		m.alpha_mode = AlphaMode::Mask(0.4);
		(m.normal_scale, m.bump_scale, m.occlusion_strength) = (Vec2::new(0.5, -2.0), 0.01, 0.75);
		m.emissive = Some([2.0, 0.5, 0.0]);
		let mut mesh = shared_edge(Map::file(String::new()), Map::file(String::new()));
		mesh.materials = vec![m, plain("b")];
		let model = build(&mesh, &Textures::default());
		let gpu = part_material(&model, 0);
		assert_eq!(gpu.alpha, ModelAlpha::Mask(0.4));
		let scalars = (gpu.normal_scale, gpu.bump_scale, gpu.occlusion_strength);
		assert_eq!(scalars, (Vec2::new(0.5, -2.0), 0.01, 0.75));
		assert_eq!(gpu.emissive, Rgba::new(2.0, 0.5, 0.0, 1.0), "HDR emission kept");
		assert_eq!(gpu.pbr, None);
	}

	#[test]
	fn parts_without_texture_coordinates_draw_their_material_without_its_maps() {
		let mesh = obj(
			b"newmtl decal\nKd 0.5 0.5 0.5\nmap_Kd decal.png\n\
			v 0 0 0\nv 1 0 0\nv 0 1 0\nvt 0 0\nvt 1 0\nvt 0 1\n\
			usemtl decal\nf 1/1 2/2 3/3\nf 3 2 1\n",
		);
		assert_eq!(mesh.parts.len(), 2, "mapped and unmapped faces part ways");
		let model = build(&mesh, &diffuse_maps([Some(texel([255; 4]))]));
		let mapped = mesh
			.parts
			.iter()
			.position(|p| p.mapped)
			.expect("mapped part");
		assert_eq!(diffuse_texture(&model, mapped), Some(0));
		assert_eq!(diffuse_texture(&model, 1 - mapped), None);
		let (with, without) = (part_material(&model, mapped), part_material(&model, 1 - mapped));
		assert_eq!(without.diffuse, with.diffuse, "the rest of the material stays");
	}

	/// A VRML-blended map's material over vertex colors, with diffuse
	/// 0.2 0.4 0.6 and opacity 0.5, given `texture`.
	fn vrml(texture: Option<Texture>) -> ModelMaterial {
		let mut m = plain("look");
		m.diffuse = Some([0.2, 0.4, 0.6]);
		m.opacity = 0.5;
		m.diffuse_map = Some(Map { blend: Blend::Vrml, ..Map::file("t.png".to_owned()) });
		let mesh = Mesh {
			positions: vec![Vec3::ZERO, Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0)],
			normals: vec![Vec3::Z; 3],
			colors: Some(vec![Rgba8::new(255, 0, 0, 255); 3]),
			uvs: Some(vec![Vec2::ZERO; 3]),
			indices: vec![0, 1, 2],
			parts: vec![part(0..3, Some(0), true)],
			materials: vec![m],
			..Mesh::default()
		};
		part_material(&build(&mesh, &diffuse_maps([texture])), 0).clone()
	}

	#[test]
	fn vrml_maps_replace_or_modulate_colors_and_alpha_by_their_channels() {
		let authored = Some(Rgba::new(0.2, 0.4, 0.6, 1.0));
		let look = |m: ModelMaterial| (m.diffuse, m.vertex_colors, m.opacity);
		assert_eq!(look(vrml(Some(texel([200, 100, 50, 255])))), (Some(WHITE), false, 0.5));
		assert_eq!(look(vrml(Some(texel([100, 50, 25, 128])))), (Some(WHITE), false, 1.0));
		assert_eq!(look(vrml(Some(texel([90, 90, 90, 255])))), (authored, true, 0.5));
		assert_eq!(look(vrml(Some(texel([60, 60, 60, 128])))), (authored, true, 1.0));
		let missing = vrml(None);
		assert_eq!(look(missing.clone()), (authored, true, 0.5));
		assert_eq!(missing.map(ModelSlot::Diffuse), None);
	}

	#[test]
	fn embedded_images_become_textures_once_without_any_request() {
		let pixels = Arc::new(Pixels {
			width:      2,
			height:     1,
			rgba:       vec![Rgba8::new(255, 0, 0, 255), Rgba8::new(0, 0, 255, 128)],
			components: 4,
		});
		let mut a = plain("a");
		let source = MapSource::Pixels(Arc::clone(&pixels));
		a.diffuse_map = Some(Map { wrap: [Wrap::Clamp, Wrap::Once], ..Map::new(source) });
		let mut b = plain("b");
		b.diffuse_map = Some(Map::new(MapSource::Pixels(Arc::clone(&pixels))));
		b.opacity_map = Some(Map::new(MapSource::Pixels(pixels)));
		let mut mesh = shared_edge(Map::file(String::new()), Map::file(String::new()));
		mesh.materials = vec![a, b];
		let model = build(&mesh, &Textures::default());
		assert_eq!(model.textures().len(), 1, "one image, shared");
		assert_eq!(model.textures()[0].bytes, [255, 0, 0, 255, 0, 0, 128, 128]);
		let map = part_material(&model, 0).map(ModelSlot::Diffuse);
		assert_eq!(map.map(|m| (m.texture, m.wrap)), Some((0, [ModelWrap::Clamp, ModelWrap::Once])));
		assert_eq!(diffuse_texture(&model, 1), Some(0));
		let opacity = part_material(&model, 1).map(ModelSlot::Opacity);
		assert_eq!(opacity.map(|m| (m.texture, m.channel)), Some((0, Some(ModelChannel::A))));
	}

	#[test]
	fn decoded_images_tell_their_channels() {
		assert_eq!(texel([80, 80, 80, 255]).components, 1);
		assert_eq!(texel([40, 40, 40, 128]).components, 2);
		assert_eq!(texel([80, 81, 80, 255]).components, 3);
		assert_eq!(texel([40, 20, 10, 128]).components, 4);
	}

	/// A 1×1 PNG of `color` holding `pixel`, decoded.
	fn png_texture(color: png::ColorType, pixel: &[u8]) -> Texture {
		let mut bytes = Vec::new();
		let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
		encoder.set_color(color);
		let mut writer = encoder.write_header().unwrap();
		writer.write_image_data(pixel).unwrap();
		writer.finish().unwrap();
		Texture::decode(&bytes, "t.png", 64).unwrap()
	}

	#[test]
	fn file_textures_take_their_class_from_the_stored_color_model() {
		let authored = Some(Rgba::new(0.2, 0.4, 0.6, 1.0));
		let look = |m: ModelMaterial| (m.diffuse, m.vertex_colors, m.opacity);
		// Gray values stored as RGB: class 3 replaces the colors.
		let rgb = png_texture(png::ColorType::Rgb, &[90, 90, 90]);
		assert_eq!(rgb.components, 3);
		assert_eq!(look(vrml(Some(rgb))), (Some(WHITE), false, 0.5));
		// Opaque RGBA: class 4 replaces the transparency with its alpha.
		let rgba = png_texture(png::ColorType::Rgba, &[90, 50, 20, 255]);
		assert_eq!(rgba.components, 4);
		assert_eq!(look(vrml(Some(rgba))), (Some(WHITE), false, 1.0));
		let gray_alpha = png_texture(png::ColorType::GrayscaleAlpha, &[90, 255]);
		assert_eq!(gray_alpha.components, 2);
		assert_eq!(look(vrml(Some(gray_alpha))), (authored, true, 1.0));
		// A baseline 8×8 one-component JPEG, every coefficient zero.
		let mut jpeg = vec![0xff, 0xd8, 0xff, 0xdb, 0, 67, 0];
		jpeg.extend([1; 64]);
		jpeg.extend([0xff, 0xc0, 0, 11, 8, 0, 8, 0, 8, 1, 1, 0x11, 0]);
		for class in [0x00, 0x10] {
			jpeg.extend([0xff, 0xc4, 0, 20, class, 1]);
			jpeg.extend([0; 15]);
			jpeg.push(0);
		}
		jpeg.extend([0xff, 0xda, 0, 8, 1, 1, 0x00, 0, 63, 0, 0x3f, 0xff, 0xd9]);
		assert_eq!(Texture::decode(&jpeg, "t.jpg", 64).unwrap().components, 1);
	}

	#[test]
	fn names_hint_formats_without_a_signature() {
		use stencil_filetype::FileType;
		assert_eq!(FileType::from_resource_name("tex\\wood.TGA"), Some(FileType::Tga));
		assert_eq!(FileType::from_resource_name("data:image/x-tga;base64,AAAA"), Some(FileType::Tga));
		assert_eq!(FileType::from_resource_name("image/ktx2"), Some(FileType::Ktx2));
		assert_eq!(FileType::from_resource_name("maps.d/noext"), None);
		assert!(Texture::decode(b"not an image", "x.bin", 64).is_err());
	}

	/// A 2×1 strip of quads mirrored about its middle edge (u runs 0 → 1 →
	/// 0 along x, v along y), normal-mapped.
	fn mirrored_strip(tangents: Option<Vec<Vec4>>) -> Mesh {
		let mut m = plain("bumpy");
		m.normal_map = Some(Map::file("n.png".to_owned()));
		Mesh {
			positions: vec![
				Vec3::new(0.0, 0.0, 0.0),
				Vec3::new(1.0, 0.0, 0.0),
				Vec3::new(2.0, 0.0, 0.0),
				Vec3::new(0.0, 1.0, 0.0),
				Vec3::new(1.0, 1.0, 0.0),
				Vec3::new(2.0, 1.0, 0.0),
			],
			normals: vec![Vec3::Z; 6],
			uvs: Some(vec![
				Vec2::new(0.0, 0.0),
				Vec2::new(1.0, 0.0),
				Vec2::new(0.0, 0.0),
				Vec2::new(0.0, 1.0),
				Vec2::new(1.0, 1.0),
				Vec2::new(0.0, 1.0),
			]),
			tangents,
			indices: vec![0, 1, 4, 0, 4, 3, 1, 2, 5, 1, 5, 4],
			parts: vec![part(0..12, Some(0), true)],
			materials: vec![m],
			..Mesh::default()
		}
	}

	#[test]
	fn mirrored_coordinates_get_mikktspace_tangents_of_both_handednesses() {
		let mut textures = Textures::default();
		textures.insert(0, Slot::Normal, texel([128, 128, 255, 255]));
		let model = build(&mirrored_strip(None), &textures);
		assert_eq!(model.vertices().len(), 8, "the seam's two vertices split");
		let range = model.parts()[0].range.clone();
		let corners: Vec<Vec4> = model.indices()[range.start as usize..range.end as usize]
			.iter()
			.map(|&i| Vec4::from(model.vertices()[i as usize].tangent))
			.collect();
		let near = |t: Vec4, want: Vec4| t.abs_diff_eq(want, 1e-4);
		for (k, &t) in corners.iter().enumerate() {
			let want = if k < 6 {
				Vec4::new(1.0, 0.0, 0.0, 1.0)
			} else {
				Vec4::new(-1.0, 0.0, 0.0, -1.0)
			};
			assert!(near(t, want), "corner {k}: {t:?}, want {want:?}");
		}
		// Without a normal map nothing is generated.
		let model = build(&mirrored_strip(None), &Textures::default());
		assert!(model.vertices().iter().all(|v| v.tangent == [0.0; 4]));
		// Tangents the file has are kept.
		let given = vec![Vec4::new(0.0, 1.0, 0.0, 1.0); 6];
		let model = build(&mirrored_strip(Some(given)), &textures);
		assert_eq!(model.vertices().len(), 6);
		assert!(
			model
				.vertices()
				.iter()
				.all(|v| v.tangent == [0.0, 1.0, 0.0, 1.0])
		);
	}

	#[test]
	fn overlapping_parts_reuse_both_sides_of_a_tangent_seam() {
		let mut mesh = mirrored_strip(None);
		mesh.parts.push(part(0..12, Some(0), true));
		mesh.parts.push(part(3..9, Some(0), true));
		let mut textures = Textures::default();
		textures.insert(0, Slot::Normal, texel([128, 128, 255, 255]));
		let model = build(&mesh, &textures);
		assert_eq!(model.vertices().len(), 8, "only the two seam vertices split");
		let indices = model.indices();
		assert_eq!(&indices[12..24], &indices[..12]);
		assert_eq!(&indices[24..], &indices[3..9]);
		assert_eq!(model.vertices()[indices[1] as usize].tangent[3], 1.0);
		assert_eq!(model.vertices()[indices[6] as usize].tangent[3], -1.0);
	}

	#[test]
	fn matching_uvs_on_an_edge_do_not_weld_different_maps() {
		let mut mesh = mirrored_strip(None);
		mesh.indices.truncate(6);
		mesh.uvs1 = Some(
			mesh
				.positions
				.iter()
				.map(|p| Vec2::new(2.0 * p.x - p.y, p.x))
				.collect(),
		);
		let mut other = mesh.materials[0].clone();
		other.normal_map.as_mut().unwrap().uv_set = 1;
		mesh.materials.push(other);
		mesh.parts = vec![part(0..3, Some(0), true), part(0..6, Some(1), true)];
		let mut textures = Textures::default();
		textures.insert_file("n.png", texel([128, 128, 255, 255]));
		let model = build(&mesh, &textures);
		assert_eq!(model.indices().len(), 9);
		for (i, &index) in model.indices().iter().enumerate() {
			let expected = if i < 3 {
				Vec4::new(1., 0., 0., 1.)
			} else {
				Vec4::new(0., -1., 0., 1.)
			};
			assert!(Vec4::from(model.vertices()[index as usize].tangent).abs_diff_eq(expected, 1e-4));
		}
	}

	#[test]
	fn overlapping_parts_keep_the_tangents_of_their_own_uv_sets() {
		let mut mesh = mirrored_strip(None);
		// Swap u and v on the second map: its tangent points along +y on
		// both quads instead of reversing at the seam.
		mesh.uvs1 = Some(
			mesh
				.positions
				.iter()
				.map(|p| Vec2::new(p.y, p.x + 3.0))
				.collect(),
		);
		let mut other = mesh.materials[0].clone();
		other.normal_map.as_mut().unwrap().uv_set = 1;
		mesh.materials.push(other);
		mesh.parts.push(part(6..12, Some(1), true));
		let mut textures = Textures::default();
		textures.insert_file("n.png", texel([128, 128, 255, 255]));
		let model = build(&mesh, &textures);
		let corners = &model.indices()[6..];
		assert_eq!(corners.len(), 12);
		for (&a, &b) in corners[..6].iter().zip(&corners[6..]) {
			let (a, b) = (&model.vertices()[a as usize], &model.vertices()[b as usize]);
			assert_eq!(a.position, b.position);
			assert!(Vec4::from(a.tangent).abs_diff_eq(Vec4::new(-1.0, 0.0, 0.0, -1.0), 1e-4));
			assert!(Vec4::from(b.tangent).abs_diff_eq(Vec4::new(0.0, 1.0, 0.0, -1.0), 1e-4));
		}
	}

	/// The mesh of the VRML scene `body`.
	fn wrl(body: &str) -> Mesh {
		let source = format!("#VRML V2.0 utf8\n{body}\n");
		parse(Format::Vrml, source.as_bytes(), Input::Complete, &Files::default()).expect("parses")
	}

	/// The light masks of the GPU materials `built`'s parts draw with.
	fn masks(built: &Built) -> Vec<[u32; 4]> {
		(0..built.model.parts().len())
			.map(|at| part_material(&built.model, at).lights)
			.collect()
	}

	#[test]
	fn scoped_lights_light_their_group_and_a_shared_material_splits_per_scope() {
		let mesh = wrl(
			"DEF A Appearance { material Material { diffuseColor 1 0 0 } }\nGroup { children \
			 [\nDirectionalLight { direction 0 -1 0 }\nShape { appearance USE A geometry Box {} }\n] \
			 }\nTransform { translation 4 0 0 children Shape { appearance USE A geometry Box {} } \
			 }\nPointLight { location 0 5 0 }",
		);
		let lights = &mesh
			.environment
			.lighting
			.as_ref()
			.expect("VRML lights")
			.lights;
		assert_eq!(lights.iter().map(|l| l.scoped).collect::<Vec<_>>(), [true, false]);
		let built = super::build(&mesh, &Textures::default());
		let mut seen = masks(&built);
		seen.sort_unstable();
		seen.dedup();
		// The group's box sees both lights, the other only the point light.
		assert_eq!(seen, [[0b10, 0, 0, 0], [0b11, 0, 0, 0]]);
		let gpu: Vec<u32> = built.model.parts().iter().map(|p| p.material).collect();
		let diffuse: Vec<_> = gpu
			.iter()
			.map(|&m| built.model.materials()[m as usize].diffuse)
			.collect();
		assert!(
			diffuse
				.iter()
				.all(|d| *d == Some(Rgba::new(1.0, 0.0, 0.0, 1.0)))
		);
		// A material changed at runtime reaches every copy, each keeping its
		// lights.
		let mut red = mesh.materials[mesh.parts[0].material.expect("material")].clone();
		red.diffuse = Some([0.0, 1.0, 0.0]);
		let at = mesh.parts[0].material.expect("material");
		let pose = Pose { materials: vec![(at, red)], ..Pose::default() };
		let state = built.state(&pose, Vec::new(), 7);
		assert_eq!(state.version, 7);
		let mut copies: Vec<(u32, [u32; 4])> = state
			.materials
			.iter()
			.map(|(gpu, m)| {
				assert_eq!(m.diffuse, Some(Rgba::new(0.0, 1.0, 0.0, 1.0)));
				(*gpu, m.lights)
			})
			.collect();
		copies.sort_unstable();
		let mut drawn: Vec<(u32, [u32; 4])> = gpu.iter().copied().zip(masks(&built)).collect();
		drawn.sort_unstable();
		drawn.dedup();
		assert!(drawn.iter().all(|d| copies.contains(d)), "{drawn:?} in {copies:?}");
	}

	#[test]
	fn vrml_scenes_bring_their_environment_and_a_black_sky_without_a_background() {
		let bare = super::build(&wrl("Shape { geometry Box {} }"), &Textures::default());
		assert_eq!(bare.state.background, Some(ModelBackground::default()));
		assert_eq!(bare.state.lighting, ModelLighting::Vrml {
			lights:    Vec::new(),
			headlight: true,
		});
		assert_eq!(bare.state.fog, None);
		assert_eq!(bare.dropped, 0);

		let mesh = wrl(
			"Background { skyColor [0 0 1] frontUrl \"front.png\" backUrl \"gone.png\" }\nFog { \
			 visibilityRange 10 fogType \"EXPONENTIAL\" }\nNavigationInfo { headlight FALSE }\nShape \
			 { geometry Box {} }",
		);
		let mut textures = Textures::default();
		let front = texel([10, 20, 30, 255]);
		textures.insert_file("front.png", front.clone());
		let built = super::build(&mesh, &textures);
		let background = built.state.background.as_ref().expect("background");
		assert_eq!(background.sky_colors, [[0.0, 0.0, 1.0]]);
		let face = background.faces[0].expect("front face");
		assert_eq!(built.model.textures()[face as usize].bytes, front.image.bytes);
		assert_eq!(background.faces[1..], [None; 5], "unloaded and unnamed faces are empty");
		let fog = built.state.fog.expect("fog");
		assert!(fog.exponential && (fog.range - 10.0).abs() < 1e-6);
		assert_eq!(built.state.lighting, ModelLighting::Vrml {
			lights:    Vec::new(),
			headlight: false,
		});

		// Other formats: the studio, nothing behind.
		let obj = super::build(&obj(b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n"), &Textures::default());
		assert_eq!(obj.state.lighting, ModelLighting::Studio);
		assert_eq!((obj.state.background.as_ref(), obj.state.fog), (None, None));
	}

	#[test]
	fn vrml_exponents_go_as_written_and_lines_draw_opaque() {
		let mesh = wrl(
			"Shape { appearance Appearance { material Material { shininess 0 transparency 0.5 } } \
			 geometry Box {} }\nShape { appearance Appearance { material Material { emissiveColor 1 \
			 1 1 transparency 0.5 } } geometry IndexedLineSet { coord Coordinate { point [0 0 0, 1 0 \
			 0] } coordIndex [0 1] } }",
		);
		let built = super::build(&mesh, &Textures::default());
		let parts = built.model.parts();
		let triangles = parts
			.iter()
			.position(|p| p.topology == Topology::Triangles)
			.expect("box");
		let lines = parts
			.iter()
			.position(|p| p.topology == Topology::Lines)
			.expect("lines");
		let solid = part_material(&built.model, triangles);
		assert_eq!(solid.shininess, 0.0);
		assert_eq!(solid.opacity, 0.5);
		assert_eq!(part_material(&built.model, lines).opacity, 1.0);
		assert!(!built.model.translucent(lines));
		// The studio keeps its exponent at least 1.
		let mut m = plain("dull");
		m.shininess = Some(0.0);
		let mut flat = shared_edge(Map::file(String::new()), Map::file(String::new()));
		flat.materials = vec![m.clone(), m];
		assert_eq!(part_material(&build(&flat, &Textures::default()), 0).shininess, 1.0);
	}

	#[test]
	fn rig_nodes_reach_vertices_and_place_the_model_at_load() {
		let mesh = wrl(
			"DEF T Transform { translation 5 0 0 children Shape { geometry Box {} } }\nShape { \
			 geometry Sphere {} }\nDEF C TimeSensor { loop TRUE }\nDEF P PositionInterpolator { key \
			 [0 1] keyValue [5 0 0, 6 0 0] }\nROUTE C.fraction_changed TO P.set_fraction\nROUTE \
			 P.value_changed TO T.set_translation",
		);
		assert!(mesh.rig.len() >= 2, "the routed transform is a rig node");
		let built = super::build(&mesh, &Textures::default());
		let model = &built.model;
		assert_eq!(model.nodes().len(), mesh.rig.len());
		let nodes = mesh.nodes.as_ref().expect("per-vertex nodes");
		assert!(
			model
				.vertices()
				.iter()
				.zip(nodes)
				.all(|(v, n)| v.node == *n)
		);
		assert!(model.vertices().iter().any(|v| v.node != 0));
		// Bounds cover the box where its node puts it (x up to 6).
		let [_, max] = model.bounds().expect("bounds");
		assert!((max[0] - 6.0).abs() < 1e-4, "{max:?}");
		// A pose's patch replaces positions, keeping the rest of each vertex.
		let patch = Patch {
			first:     0,
			positions: vec![Vec3::new(9.0, 9.0, 9.0)],
			normals:   vec![Vec3::new(0.0, 1.0, 0.0)],
			colors:    None,
			uvs:       None,
		};
		let (first, vertices) = built.patch(&patch).expect("in range");
		assert_eq!((first, vertices[0].position), (0, Vec3::new(9.0, 9.0, 9.0)));
		assert_eq!(vertices[0].node, model.vertices()[0].node);
		let far = Patch { first: u32::MAX, ..patch };
		assert_eq!(built.patch(&far), None);
	}
}
