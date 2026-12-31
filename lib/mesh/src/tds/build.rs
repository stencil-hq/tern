//! Places the scene's meshes (as stored, or once per keyframer node) and
//! its first camera in Y-up model space, smoothing normals by smoothing
//! group.

use stencil_hash::HashMap;
use stencil_math::{Mat3, Mat4, Vec2, Vec3};

use super::{
	EDGE_AB, EDGE_BC, EDGE_CA, Face, NO_GROUP, Scene, TriMesh, WRAP_U, WRAP_V, Z_UP_TO_Y_UP,
	keyframer::{self, Kind, Node},
};
use crate::mesh::{Groups, Material, Mesh, Primitive, Stats, Viewpoint, unit};

/// Most vertices instancing may produce; nodes placing copies past it are
/// skipped, so a small hostile file cannot demand unbounded memory.
const MAX_VERTICES: usize = 1 << 25;

/// The mesh of `scene`.
pub(super) fn build(scene: &Scene) -> Mesh {
	let base = Z_UP_TO_Y_UP * Mat4::from_scale(Vec3::splat(scene.scale));
	let worlds = keyframer::worlds(&scene.nodes);
	let mut placements: HashMap<&str, Vec<usize>> = HashMap::default();
	for (i, node) in scene.nodes.iter().enumerate() {
		if node.kind == Kind::Object {
			placements.entry(node.name.as_str()).or_default().push(i);
		}
	}
	let mut builder = Builder::new(scene);
	for mesh in &scene.meshes {
		let Some(nodes) = placements.get(mesh.name.as_str()) else {
			builder.emit(mesh, base);
			continue;
		};
		let local = local(mesh);
		for &i in nodes {
			let node = &scene.nodes[i];
			if !node.hidden {
				builder.emit(mesh, base * worlds[i] * Mat4::from_translation(-node.pivot) * local);
			}
		}
	}
	let mut mesh = builder.finish();
	mesh.viewpoint = viewpoint(scene, &worlds, base);
	mesh
}

/// From a mesh's stored (world) vertices to its local coordinates: the
/// inverse `MESH_MATRIX`, and for a mirrored one lib3ds's x flip (3ds Max
/// writes the node transform of a mirrored object unmirrored).
fn local(mesh: &TriMesh) -> Mat4 {
	let det = mesh.matrix.determinant();
	if det == 0.0 || !det.is_finite() {
		return Mat4::IDENTITY;
	}
	let inverse = mesh.matrix.inverse();
	if det < 0.0 {
		Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0)) * inverse
	} else {
		inverse
	}
}

/// The mesh being assembled, and scratch space reused across meshes.
struct Builder<'s> {
	/// What is drawn.
	scene:     &'s Scene,
	/// Scene material index by name (the first of a name wins).
	by_name:   HashMap<&'s str, usize>,
	/// Per scene material, its index in `materials` once a face uses it.
	used:      Vec<Option<usize>>,
	/// Materials in first-use order.
	materials: Vec<Material>,
	/// Output positions.
	positions: Vec<Vec3>,
	/// Output normals.
	normals:   Vec<Vec3>,
	/// Output texture coordinates (zero for unmapped meshes).
	uvs:       Vec<Vec2>,
	/// Some emitted mesh has texture coordinates.
	mapped:    bool,
	/// Index runs per (primitive, material).
	groups:    Groups,
	/// Counts.
	stats:     Stats,
	/// Scratch: the current mesh's vertices placed.
	placed:    Vec<Vec3>,
	/// Scratch: per face, its unit normal in final winding (zero when
	/// invalid or degenerate).
	facing:    Vec<Vec3>,
	/// Scratch: per face, its effective smoothing mask (0: flat).
	masks:     Vec<u32>,
	/// Scratch: per face, its scene material.
	material:  Vec<Option<usize>>,
	/// Scratch: smoothed faces around each vertex, `start[v]..start[v+1]`
	/// in `around`.
	start:     Vec<u32>,
	/// Scratch: see `start`.
	around:    Vec<u32>,
	/// Scratch: output vertex by (vertex, smoothing mask, seam shifts).
	vertices:  HashMap<(u16, u32, u8), u32>,
}

impl<'s> Builder<'s> {
	/// An empty mesh for `scene`.
	fn new(scene: &'s Scene) -> Self {
		let mut by_name = HashMap::default();
		for (i, entry) in scene.materials.iter().enumerate() {
			by_name.entry(entry.material.name.as_str()).or_insert(i);
		}
		Self {
			scene,
			by_name,
			used: vec![None; scene.materials.len()],
			materials: Vec::new(),
			positions: Vec::new(),
			normals: Vec::new(),
			uvs: Vec::new(),
			mapped: false,
			groups: Groups::default(),
			stats: Stats::default(),
			placed: Vec::new(),
			facing: Vec::new(),
			masks: Vec::new(),
			material: Vec::new(),
			start: Vec::new(),
			around: Vec::new(),
			vertices: HashMap::default(),
		}
	}

	/// Adds a copy of `mesh` placed by `m` (stored vertices to model
	/// space).
	fn emit(&mut self, mesh: &TriMesh, m: Mat4) {
		if self.positions.len().saturating_add(mesh.faces.len() * 3) > MAX_VERTICES {
			self.stats.skipped += mesh.faces.len();
			return;
		}
		let mirrored = Mat3::from_mat4(m).determinant() < 0.0;
		self.placed.clear();
		self
			.placed
			.extend(mesh.points.iter().map(|&p| m.transform_point3(p)));
		self.classify(mesh, mirrored);
		self.adjacency(mesh);
		let mapped = !mesh.uvs.is_empty();
		self.mapped |= mapped;
		self.vertices.clear();
		for (f, face) in mesh.faces.iter().enumerate() {
			if face
				.corners
				.iter()
				.any(|&c| usize::from(c) >= self.placed.len())
			{
				self.stats.skipped += 1;
				continue;
			}
			let scene_material = self.material[f];
			let wire = scene_material.is_some_and(|i| self.scene.materials[i].wire);
			let material = scene_material.map(|i| self.use_material(i));
			let shifts = seam_shifts(mesh, *face);
			let mask = self.masks[f];
			let out: [u32; 3] =
				std::array::from_fn(|k| self.vertex(mesh, face.corners[k], mask, shifts[k]));
			self.stats.faces += 1;
			if wire {
				// Edges authored invisible (quad diagonals) are not drawn;
				// writers that set no visibility flags at all mean every
				// edge.
				let flags = face.flags & (EDGE_AB | EDGE_BC | EDGE_CA);
				let lines = self.groups.target(Primitive::Lines, material);
				for (edge, a, b) in [(EDGE_AB, 0, 1), (EDGE_BC, 1, 2), (EDGE_CA, 2, 0)] {
					if flags == 0 || flags & edge != 0 {
						lines.extend([out[a], out[b]]);
						self.stats.lines += 1;
					}
				}
			} else {
				let tri = if mirrored {
					[out[0], out[2], out[1]]
				} else {
					out
				};
				let target = if mapped {
					self.groups.target(Primitive::Triangles, material)
				} else {
					self.groups.target_unmapped(Primitive::Triangles, material)
				};
				target.extend(tri);
				self.stats.triangles += 1;
			}
		}
	}

	/// Fills the per-face scratch: scene material, smoothing mask (0 for
	/// invalid faces and flat or wire materials) and unit normal in the
	/// final winding.
	fn classify(&mut self, mesh: &TriMesh, mirrored: bool) {
		self.facing.clear();
		self.masks.clear();
		self.material.clear();
		let groups: Vec<Option<usize>> = mesh
			.groups
			.iter()
			.map(|name| self.by_name.get(name.as_str()).copied())
			.collect();
		for (f, face) in mesh.faces.iter().enumerate() {
			let material = match mesh.face_group.get(f) {
				Some(&g) if g != NO_GROUP => groups.get(g as usize).copied().flatten(),
				_ => None,
			};
			self.material.push(material);
			let corners = face
				.corners
				.map(|c| self.placed.get(usize::from(c)).copied());
			let [Some(a), Some(b), Some(c)] = corners else {
				self.facing.push(Vec3::ZERO);
				self.masks.push(0);
				continue;
			};
			let normal = (b - a).cross(c - a).normalize_or_zero();
			self.facing.push(if mirrored { -normal } else { normal });
			let faceted = material.is_some_and(|i| {
				let entry = &self.scene.materials[i];
				entry.flat || entry.wire
			});
			let mask = mesh.smoothing.get(f).copied().unwrap_or(0);
			self.masks.push(if faceted { 0 } else { mask });
		}
	}

	/// Lists the smoothed faces around each vertex (`start`, `around`).
	fn adjacency(&mut self, mesh: &TriMesh) {
		self.start.clear();
		self.start.resize(self.placed.len() + 1, 0);
		let smoothed = || {
			mesh
				.faces
				.iter()
				.zip(&self.masks)
				.enumerate()
				.filter(|(_, (_, mask))| **mask != 0)
				.map(|(f, (face, _))| (f, face))
		};
		for (_, face) in smoothed() {
			for &c in &face.corners {
				self.start[usize::from(c) + 1] += 1;
			}
		}
		for v in 1..self.start.len() {
			self.start[v] += self.start[v - 1];
		}
		let total = self.start.last().copied().unwrap_or(0) as usize;
		self.around.clear();
		self.around.resize(total, 0);
		let mut fill: Vec<u32> = self.start.clone();
		for (f, face) in smoothed() {
			for &c in &face.corners {
				let at = &mut fill[usize::from(c)];
				self.around[*at as usize] = f as u32;
				*at += 1;
			}
		}
	}

	/// The output vertex of `v` in a face with smoothing `mask`, its
	/// texture coordinates shifted across the seam by `shift`.
	fn vertex(&mut self, mesh: &TriMesh, v: u16, mask: u32, shift: u8) -> u32 {
		if let Some(&at) = self.vertices.get(&(v, mask, shift)) {
			return at;
		}
		let at = self.positions.len() as u32;
		let i = usize::from(v);
		let normal = if mask == 0 {
			Vec3::ZERO
		} else {
			self.smooth(mesh, v, mask)
		};
		self.positions.push(self.placed[i]);
		self.normals.push(normal);
		let mut uv = mesh.uvs.get(i).copied().unwrap_or_default();
		uv.x += f32::from(shift & 1);
		uv.y += f32::from(shift >> 1);
		self.uvs.push(uv);
		self.vertices.insert((v, mask, shift), at);
		at
	}

	/// The normal at `v` of faces with smoothing `mask`: the corner-angle
	/// weighted normals of the faces around it sharing a group with it.
	fn smooth(&self, mesh: &TriMesh, v: u16, mask: u32) -> Vec3 {
		let i = usize::from(v);
		let run = self.start[i] as usize..self.start[i + 1] as usize;
		let mut sum = Vec3::ZERO;
		for &f in &self.around[run] {
			let f = f as usize;
			if self.masks[f] & mask == 0 {
				continue;
			}
			let corners = mesh.faces[f].corners;
			let Some(k) = corners.iter().position(|&c| c == v) else {
				continue;
			};
			let p = |k: usize| self.placed[usize::from(corners[k % 3])];
			let angle = (p(k + 1) - p(k)).angle_between(p(k + 2) - p(k));
			sum += self.facing[f] * angle;
		}
		unit(sum)
	}

	/// The output index of scene material `i`, added on first use.
	fn use_material(&mut self, i: usize) -> usize {
		if let Some(at) = self.used[i] {
			return at;
		}
		let at = self.materials.len();
		self
			.materials
			.push(self.scene.materials[i].material.clone());
		self.used[i] = Some(at);
		at
	}

	/// The assembled mesh.
	fn finish(self) -> Mesh {
		let (indices, parts) = self.groups.finish();
		let stats = Stats { vertices: self.positions.len(), ..self.stats };
		Mesh {
			positions: self.positions,
			normals: self.normals,
			uvs: self.mapped.then_some(self.uvs),
			indices,
			parts,
			materials: self.materials,
			stats,
			..Mesh::default()
		}
	}
}

/// Per corner of a face flagged as crossing a texture seam, which
/// coordinates (bit 0 u, bit 1 v) move up by one so the face does not
/// stretch back across the whole image: those more than half the image
/// below the face's largest.
fn seam_shifts(mesh: &TriMesh, face: Face) -> [u8; 3] {
	let mut shifts = [0; 3];
	if mesh.uvs.is_empty() {
		return shifts;
	}
	for (axis, flag, bit) in [(0, WRAP_U, 1), (1, WRAP_V, 2)] {
		if face.flags & flag == 0 {
			continue;
		}
		let t = face
			.corners
			.map(|c| mesh.uvs.get(usize::from(c)).map_or_default(|uv| uv[axis]));
		let max = t[0].max(t[1]).max(t[2]);
		for (shift, t) in shifts.iter_mut().zip(t) {
			if t < max - 0.5 {
				*shift |= bit;
			}
		}
	}
	shifts
}

/// The first camera's view in model space, at frame 0 when the keyframer
/// moves it: eye, target, roll (about the view direction, up starting
/// from world Z as lib3ds does) and the lens's field of view.
fn viewpoint(scene: &Scene, worlds: &[Mat4], base: Mat4) -> Option<Viewpoint> {
	let camera = scene.cameras.first()?;
	let node = |kind: Kind| {
		scene
			.nodes
			.iter()
			.position(|n: &Node| n.kind == kind && n.name == camera.name)
	};
	let mut position = camera.position;
	let mut target = camera.target;
	let mut roll = camera.roll;
	// 3ds Max's lens: 36 mm film across the width.
	let mut fov = if camera.lens > 0.0 && camera.lens.is_finite() {
		2.0 * (18.0 / camera.lens).atan()
	} else {
		45f32.to_radians()
	};
	if let Some(i) = node(Kind::Camera) {
		position = worlds[i].transform_point3(Vec3::ZERO);
		let n = &scene.nodes[i];
		roll = n.roll.unwrap_or(roll);
		if let Some(degrees) = n.fov.filter(|f| *f > 0.0 && *f < 180.0) {
			fov = degrees.to_radians();
		}
	}
	if let Some(i) = node(Kind::Target) {
		target = worlds[i].transform_point3(Vec3::ZERO);
	}
	if !position.is_finite() {
		return None;
	}
	let axes = keyframer::look_at(target - position, roll)?;
	let to_model = Mat3::from_mat4(base);
	Some(Viewpoint {
		position: base.transform_point3(position),
		direction: (to_model * -axes.z_axis).normalize_or_zero(),
		up: (to_model * axes.y_axis).normalize_or_zero(),
		// The field spans the width; a 4:3 frame's height is the smaller
		// side.
		fov: 2.0 * ((fov * 0.5).tan() * 0.75).atan(),
		ortho: None,
		..Viewpoint::default()
	})
}
