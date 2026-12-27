//! The diagram's model: tables, columns and foreign-key links read from the
//! connection's schema, and the deterministic auto layout that positions the
//! table boxes without overlap.
//!
//! [`Diagram::from_schema`] flattens every schema's tables into one list
//! (schema-qualified [`ObjectId`]s keep same-named tables in attached
//! databases apart), marks primary- and foreign-key columns, and resolves each
//! declared foreign key to one [`Link`] per source column. Target tables are
//! matched case-insensitively within the source table's schema, as SQLite
//! resolves them; a key that names no target columns implicitly references the
//! target's primary key, resolved column-by-column when the key and the
//! primary key have the same arity, and left as a table-level link
//! (`to_column: None`) otherwise.
//!
//! [`Diagram::layout`] assigns each table a `(x, y)` position: weakly connected
//! components are found from the links, each component is layered by BFS depth
//! from its first table. Components wrap into rows, with layers left to right
//! and tables stacked vertically within a layer. The result is
//! deterministic (same schema, same positions) and overlap-free by
//! construction.
//!
//! Limits of the schema metadata: only foreign keys declared with a
//! `REFERENCES` clause exist in the schema (SQLite has no others); views,
//! indices and triggers get no boxes; a key whose target table is not in the
//! same schema (dropped, or in a database not attached) yields no link;
//! expression primary-key columns (e.g. `PRIMARY KEY (lower(name))`) cannot be
//! resolved to a column row; and a table whose `CREATE` statement the parser
//! did not fully understand ([`Table::fully_parsed`]) may have incomplete
//! constraints, so its keys and links can be missing.

use stencil_db::sqlite::{
	ObjectId,
	schema::{ForeignKey, Schema, Table as SchemaTable},
};
use stencil_hash::HashMap;

/// The width of a table box (px).
pub(super) const TABLE_WIDTH: f32 = 212.0;
/// The height of a table box's header row (px).
pub(super) const HEADER_HEIGHT: f32 = 36.0;
/// The height of one column row (px).
pub(super) const ROW_HEIGHT: f32 = 24.0;

/// Horizontal gap between layout layers within a component (px).
const COLUMN_GAP: f32 = 64.0;
/// Vertical gap between table boxes stacked in a layer (px).
const ROW_GAP: f32 = 24.0;
/// Horizontal gap between connected components (px).
const COMPONENT_GAP: f32 = 80.0;
/// Outer margin around the whole diagram (px).
const MARGIN: f32 = 24.0;

/// The diagram: every table as a box, every declared foreign key as a link.
pub(super) struct Diagram {
	/// The table boxes, in schema order then name order.
	pub tables: Vec<Table>,
	/// The foreign-key links, as column-row to column-row edges.
	pub links:  Vec<Link>,
}

/// A table box: its schema-qualified identity and column rows.
pub(super) struct Table {
	/// Schema-qualified identity (`main.users`, `aux.users`).
	pub id:      ObjectId,
	/// The column rows, in declaration order.
	pub columns: Vec<Column>,
}

/// One column row in a table box.
pub(super) struct Column {
	/// The column name.
	pub name:    String,
	/// The declared type as written (`VARCHAR(10)`), empty when none.
	pub ty:      String,
	/// Whether the column is part of the table's primary key.
	pub primary: bool,
	/// Whether the column is part of a declared foreign key.
	pub foreign: bool,
}

/// A foreign-key edge: from a column row of one table to a column row of
/// another (or the same, for a self-reference).
pub(super) struct Link {
	/// Index into [`Diagram::tables`] of the referencing table.
	pub from:        usize,
	/// Index into [`Table::columns`] of the referencing column.
	pub from_column: usize,
	/// Index into [`Diagram::tables`] of the referenced table.
	pub to:          usize,
	/// Index into [`Table::columns`] of the referenced column, `None` when
	/// the key implicitly references the primary key and it could not be
	/// resolved to a single column (no primary key, expression column, or
	/// arity mismatch between the key and the primary key).
	pub to_column:   Option<usize>,
}

impl Diagram {
	/// Builds the diagram from the connection's schema: every table of every
	/// schema (attached databases included), and a link per column of every
	/// declared foreign key whose target table resolves in the same schema.
	pub(super) fn from_schema(schema: &Schema) -> Self {
		let mut tables = Vec::new();
		let mut links = Vec::new();

		for (schema_name, objects) in &schema.schemata {
			// Collect this schema's tables and index them case-insensitively.
			let mut by_name: HashMap<String, usize> = HashMap::default();
			for (table_name, table) in &objects.tables {
				let columns = table
					.fields
					.iter()
					.map(|f| Column {
						name:    f.name.clone(),
						ty:      f.ty.clone(),
						primary: table.is_pk(&f.name),
						foreign: table
							.foreign_keys()
							.any(|fk| fk.columns.iter().any(|c| c.eq_ignore_ascii_case(&f.name))),
					})
					.collect();
				by_name.insert(table_name.to_ascii_lowercase(), tables.len());
				tables
					.push(Table { id: ObjectId::new(schema_name.clone(), table_name.clone()), columns });
			}

			// Resolve this schema's foreign keys.
			for (table_name, table) in &objects.tables {
				let from_idx = by_name[&table_name.to_ascii_lowercase()];
				for fk in table.foreign_keys() {
					let Some(&to_idx) = by_name.get(&fk.table.to_ascii_lowercase()) else {
						continue;
					};
					let target = &objects.tables[&tables[to_idx].id.name];
					let target_cols = resolve_target_columns(target, fk);
					for (j, col_name) in fk.columns.iter().enumerate() {
						let Some(from_column) = table.field_index(col_name) else {
							continue;
						};
						links.push(Link {
							from: from_idx,
							from_column,
							to: to_idx,
							to_column: target_cols.get(j).copied().flatten(),
						});
					}
				}
			}
		}

		Self { tables, links }
	}

	/// Positions every table box: connected components packed into rows, each
	/// layered left to right by BFS depth from its first table, tables
	/// stacked vertically within a layer. Deterministic and overlap-free.
	pub(super) fn layout(&self) -> Vec<(f32, f32)> {
		let n = self.tables.len();
		if n == 0 {
			return Vec::new();
		}

		let heights: Vec<f32> = self
			.tables
			.iter()
			.map(|t| HEADER_HEIGHT + t.columns.len() as f32 * ROW_HEIGHT)
			.collect();

		// Undirected adjacency for component detection (self-edges ignored).
		let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
		for link in &self.links {
			if link.from < n && link.to < n && link.from != link.to {
				adj[link.from].push(link.to);
				adj[link.to].push(link.from);
			}
		}
		for a in &mut adj {
			a.sort_unstable();
			a.dedup();
		}

		let mut layer = vec![usize::MAX; n];
		let mut positions = vec![(0.0, 0.0); n];
		let step_x = TABLE_WIDTH + COLUMN_GAP;
		let row_width = (n as f32).sqrt().ceil().max(3.0) * (TABLE_WIDTH + COMPONENT_GAP);
		let mut component_x = MARGIN;
		let mut component_y = MARGIN;
		let mut row_height = 0.0f32;
		for start in 0..n {
			if layer[start] != usize::MAX {
				continue;
			}
			// Breadth-first traversal groups this component into layers.
			layer[start] = 0;
			let mut queue = vec![start];
			let mut layers = vec![Vec::new()];
			let mut head = 0;
			while head < queue.len() {
				let node = queue[head];
				head += 1;
				let depth = layer[node];
				if depth == layers.len() {
					layers.push(Vec::new());
				}
				layers[depth].push(node);
				for &next in &adj[node] {
					if layer[next] == usize::MAX {
						layer[next] = depth + 1;
						queue.push(next);
					}
				}
			}
			let component_width = (layers.len() - 1) as f32 * step_x + TABLE_WIDTH;
			if component_x > MARGIN && component_x + component_width > MARGIN + row_width {
				component_x = MARGIN;
				component_y += row_height + COMPONENT_GAP;
				row_height = 0.0;
			}
			for (column, mut nodes) in layers.into_iter().enumerate() {
				nodes.sort_unstable();
				let x = component_x + column as f32 * step_x;
				let mut y = component_y;
				for node in nodes {
					positions[node] = (x, y);
					row_height = row_height.max(y + heights[node] - component_y);
					y += heights[node] + ROW_GAP;
				}
			}
			component_x += component_width + COMPONENT_GAP;
		}

		positions
	}
}

/// Resolves the target column index for each source column of a foreign key.
///
/// When the key names target columns explicitly, each is matched
/// case-insensitively against the target table's fields. When it names none,
/// the target's primary key is used implicitly: column-by-column when the key
/// and the primary key have the same arity, otherwise `None` for every column
/// (a table-level link).
fn resolve_target_columns(target: &SchemaTable, fk: &ForeignKey) -> Vec<Option<usize>> {
	if fk.target_columns.is_empty() {
		let pk = target.primary_key_columns();
		if !pk.is_empty() && pk.len() == fk.columns.len() {
			pk.iter()
				.map(|c| {
					if c.is_expr {
						None
					} else {
						target.field_index(&c.name_or_expr)
					}
				})
				.collect()
		} else {
			vec![None; fk.columns.len()]
		}
	} else {
		fk.target_columns
			.iter()
			.map(|name| target.field_index(name))
			.collect()
	}
}

#[cfg(test)]
mod tests {
	use stencil_db::sqlite::{
		ObjectId,
		schema::{
			Constraint, Field, ForeignKey, IndexedColumn, PrimaryKey, Schema, Table as SchemaTable,
		},
	};

	use super::{Diagram, HEADER_HEIGHT, ROW_HEIGHT, TABLE_WIDTH};

	fn table(name: &str, fields: &[(&str, &str)]) -> SchemaTable {
		let mut t = SchemaTable::new(name);
		t.fields = fields.iter().map(|(n, ty)| Field::new(*n, *ty)).collect();
		t
	}

	fn with_pk(mut t: SchemaTable, columns: &[&str]) -> SchemaTable {
		t.constraints.push(Constraint::PrimaryKey(PrimaryKey {
			columns: columns.iter().map(|c| IndexedColumn::column(*c)).collect(),
			..PrimaryKey::default()
		}));
		t
	}

	fn with_fk(
		mut t: SchemaTable,
		columns: &[&str],
		target_table: &str,
		target_columns: &[&str],
	) -> SchemaTable {
		t.constraints.push(Constraint::ForeignKey(ForeignKey {
			columns: columns.iter().map(|c| c.to_string()).collect(),
			table: target_table.to_string(),
			target_columns: target_columns.iter().map(|c| c.to_string()).collect(),
			..ForeignKey::default()
		}));
		t
	}

	fn schema_with(schemata: &[(&str, Vec<SchemaTable>)]) -> Schema {
		let mut schema = Schema::new();
		for (name, tables) in schemata {
			let objects = schema.add_schema(name);
			for t in tables {
				objects.tables.insert(t.name.clone(), t.clone());
			}
		}
		schema
	}

	#[test]
	fn empty_schema_gives_empty_diagram() {
		let diagram = Diagram::from_schema(&Schema::new());
		assert!(diagram.tables.is_empty());
		assert!(diagram.links.is_empty());
		assert!(diagram.layout().is_empty());
	}

	#[test]
	fn tables_come_from_every_schema_with_qualified_ids() {
		let schema = schema_with(&[
			("main", vec![table("users", &[("id", "INTEGER")])]),
			("aux", vec![table("users", &[("id", "INTEGER")])]),
		]);
		let diagram = Diagram::from_schema(&schema);
		assert_eq!(diagram.tables.len(), 2);
		assert_eq!(diagram.tables[0].id, ObjectId::new("aux", "users"));
		assert_eq!(diagram.tables[1].id, ObjectId::new("main", "users"));
		assert!(diagram.links.is_empty());
	}

	#[test]
	fn columns_carry_name_type_and_key_marks() {
		let users = with_pk(
			with_fk(
				table("users", &[("id", "INTEGER"), ("team_id", "INTEGER"), ("name", "TEXT")]),
				&["team_id"],
				"teams",
				&["id"],
			),
			&["id"],
		);
		let teams = with_pk(table("teams", &[("id", "INTEGER")]), &["id"]);
		let schema = schema_with(&[("main", vec![teams, users])]);
		let diagram = Diagram::from_schema(&schema);

		let users = &diagram.tables[1];
		assert_eq!(users.columns.len(), 3);
		assert_eq!(users.columns[0].name, "id");
		assert_eq!(users.columns[0].ty, "INTEGER");
		assert!(users.columns[0].primary);
		assert!(!users.columns[0].foreign);
		assert_eq!(users.columns[1].name, "team_id");
		assert!(!users.columns[1].primary);
		assert!(users.columns[1].foreign);
		assert_eq!(users.columns[2].name, "name");
		assert!(!users.columns[2].primary);
		assert!(!users.columns[2].foreign);
	}

	#[test]
	fn single_column_fk_links_source_to_explicit_target_column() {
		let teams = with_pk(table("teams", &[("id", "INTEGER"), ("name", "TEXT")]), &["id"]);
		let users = with_fk(
			table("users", &[("id", "INTEGER"), ("team_id", "INTEGER")]),
			&["team_id"],
			"teams",
			&["id"],
		);
		let schema = schema_with(&[("main", vec![teams, users])]);
		let diagram = Diagram::from_schema(&schema);

		assert_eq!(diagram.links.len(), 1);
		let link = &diagram.links[0];
		assert_eq!(link.from, 1); // users
		assert_eq!(link.from_column, 1); // team_id
		assert_eq!(link.to, 0); // teams
		assert_eq!(link.to_column, Some(0)); // id
	}

	#[test]
	fn fk_target_resolution_is_case_insensitive_within_schema() {
		let teams = with_pk(table("Teams", &[("Id", "INTEGER")]), &["Id"]);
		let users = with_fk(
			table("users", &[("id", "INTEGER"), ("team_id", "INTEGER")]),
			&["team_id"],
			"TEAMS",
			&["ID"],
		);
		let schema = schema_with(&[("main", vec![teams, users])]);
		let diagram = Diagram::from_schema(&schema);

		assert_eq!(diagram.links.len(), 1);
		assert_eq!(diagram.links[0].to, 0);
		assert_eq!(diagram.links[0].to_column, Some(0));
	}

	#[test]
	fn fk_referencing_missing_table_yields_no_link() {
		let users = with_fk(
			table("users", &[("id", "INTEGER"), ("team_id", "INTEGER")]),
			&["team_id"],
			"nonexistent",
			&["id"],
		);
		let schema = schema_with(&[("main", vec![users])]);
		let diagram = Diagram::from_schema(&schema);
		assert!(diagram.links.is_empty());
	}

	#[test]
	fn fk_without_target_columns_implicitly_references_single_column_pk() {
		let teams = with_pk(table("teams", &[("id", "INTEGER"), ("name", "TEXT")]), &["id"]);
		let users = with_fk(
			table("users", &[("id", "INTEGER"), ("team_id", "INTEGER")]),
			&["team_id"],
			"teams",
			&[],
		);
		let schema = schema_with(&[("main", vec![teams, users])]);
		let diagram = Diagram::from_schema(&schema);

		assert_eq!(diagram.links.len(), 1);
		assert_eq!(diagram.links[0].to_column, Some(0)); // teams.id
	}

	#[test]
	fn fk_without_target_columns_and_no_pk_gives_table_level_link() {
		let teams = table("teams", &[("id", "INTEGER"), ("name", "TEXT")]);
		let users = with_fk(
			table("users", &[("id", "INTEGER"), ("team_id", "INTEGER")]),
			&["team_id"],
			"teams",
			&[],
		);
		let schema = schema_with(&[("main", vec![teams, users])]);
		let diagram = Diagram::from_schema(&schema);

		assert_eq!(diagram.links.len(), 1);
		assert_eq!(diagram.links[0].to_column, None);
	}

	#[test]
	fn composite_fk_with_explicit_targets_links_each_column_pair() {
		let pairs =
			with_pk(table("pairs", &[("a", "INTEGER"), ("b", "INTEGER"), ("note", "TEXT")]), &[
				"a", "b",
			]);
		let refs =
			with_fk(table("refs", &[("x", "INTEGER"), ("y", "INTEGER")]), &["x", "y"], "pairs", &[
				"a", "b",
			]);
		let schema = schema_with(&[("main", vec![pairs, refs])]);
		let diagram = Diagram::from_schema(&schema);

		assert_eq!(diagram.links.len(), 2);
		assert_eq!(diagram.links[0].from_column, 0); // x
		assert_eq!(diagram.links[0].to_column, Some(0)); // a
		assert_eq!(diagram.links[1].from_column, 1); // y
		assert_eq!(diagram.links[1].to_column, Some(1)); // b
	}

	#[test]
	fn composite_fk_with_implicit_composite_pk_links_by_position() {
		let pairs = with_pk(table("pairs", &[("a", "INTEGER"), ("b", "INTEGER")]), &["a", "b"]);
		let refs =
			with_fk(table("refs", &[("x", "INTEGER"), ("y", "INTEGER")]), &["x", "y"], "pairs", &[]);
		let schema = schema_with(&[("main", vec![pairs, refs])]);
		let diagram = Diagram::from_schema(&schema);

		assert_eq!(diagram.links.len(), 2);
		assert_eq!(diagram.links[0].to_column, Some(0)); // a
		assert_eq!(diagram.links[1].to_column, Some(1)); // b
	}

	#[test]
	fn composite_fk_with_arity_mismatch_gives_table_level_links() {
		let teams = with_pk(table("teams", &[("id", "INTEGER")]), &["id"]);
		let refs =
			with_fk(table("refs", &[("x", "INTEGER"), ("y", "INTEGER")]), &["x", "y"], "teams", &[]);
		let schema = schema_with(&[("main", vec![teams, refs])]);
		let diagram = Diagram::from_schema(&schema);

		assert_eq!(diagram.links.len(), 2);
		assert_eq!(diagram.links[0].to_column, None);
		assert_eq!(diagram.links[1].to_column, None);
	}

	#[test]
	fn self_referencing_fk_links_table_to_itself() {
		let employees = with_pk(
			with_fk(
				table("employees", &[("id", "INTEGER"), ("manager_id", "INTEGER")]),
				&["manager_id"],
				"employees",
				&["id"],
			),
			&["id"],
		);
		let schema = schema_with(&[("main", vec![employees])]);
		let diagram = Diagram::from_schema(&schema);

		assert_eq!(diagram.links.len(), 1);
		assert_eq!(diagram.links[0].from, 0);
		assert_eq!(diagram.links[0].to, 0);
		assert_eq!(diagram.links[0].from_column, 1); // manager_id
		assert_eq!(diagram.links[0].to_column, Some(0)); // id
	}

	#[test]
	fn fk_columns_are_marked_foreign_even_in_composite_keys() {
		let pairs = with_pk(table("pairs", &[("a", "INTEGER"), ("b", "INTEGER")]), &["a", "b"]);
		let refs = with_fk(
			table("refs", &[("x", "INTEGER"), ("y", "INTEGER"), ("z", "TEXT")]),
			&["x", "y"],
			"pairs",
			&["a", "b"],
		);
		let schema = schema_with(&[("main", vec![pairs, refs])]);
		let diagram = Diagram::from_schema(&schema);

		let refs = &diagram.tables[1];
		assert!(refs.columns[0].foreign); // x
		assert!(refs.columns[1].foreign); // y
		assert!(!refs.columns[2].foreign); // z
	}

	#[test]
	fn cross_schema_fk_resolves_only_within_source_schema() {
		// aux.users references "teams" — only main.teams exists, so no link.
		let teams = with_pk(table("teams", &[("id", "INTEGER")]), &["id"]);
		let users = with_fk(
			table("users", &[("id", "INTEGER"), ("team_id", "INTEGER")]),
			&["team_id"],
			"teams",
			&["id"],
		);
		let schema = schema_with(&[("main", vec![teams]), ("aux", vec![users])]);
		let diagram = Diagram::from_schema(&schema);
		assert!(diagram.links.is_empty());
	}

	#[test]
	fn layout_is_deterministic_and_overlap_free() {
		let teams = with_pk(table("teams", &[("id", "INTEGER"), ("name", "TEXT")]), &["id"]);
		let users = with_pk(
			with_fk(
				table("users", &[("id", "INTEGER"), ("team_id", "INTEGER"), ("name", "TEXT")]),
				&["team_id"],
				"teams",
				&["id"],
			),
			&["id"],
		);
		let logs = table("logs", &[("id", "INTEGER"), ("message", "TEXT")]);
		let schema = schema_with(&[("main", vec![logs, teams, users])]);
		let diagram = Diagram::from_schema(&schema);

		let first = diagram.layout();
		let second = diagram.layout();
		assert_eq!(first, second, "layout must be deterministic");
		assert_eq!(first.len(), 3);

		// No two boxes overlap.
		for i in 0..first.len() {
			for j in i + 1..first.len() {
				let (ax, ay) = first[i];
				let (bx, by) = first[j];
				let a_h = HEADER_HEIGHT + diagram.tables[i].columns.len() as f32 * ROW_HEIGHT;
				let b_h = HEADER_HEIGHT + diagram.tables[j].columns.len() as f32 * ROW_HEIGHT;
				let overlap =
					ax < bx + TABLE_WIDTH && bx < ax + TABLE_WIDTH && ay < by + b_h && by < ay + a_h;
				assert!(!overlap, "tables {i} and {j} overlap");
			}
		}
	}

	#[test]
	fn layout_places_disconnected_tables_in_separate_components() {
		let a = table("a", &[("id", "INTEGER")]);
		let b = table("b", &[("id", "INTEGER")]);
		let c = table("c", &[("id", "INTEGER")]);
		let schema = schema_with(&[("main", vec![a, b, c])]);
		let diagram = Diagram::from_schema(&schema);
		let positions = diagram.layout();

		// Three disconnected single-table components sit side by side.
		assert_eq!(positions.len(), 3);
		assert!(positions[0].0 < positions[1].0);
		assert!(positions[1].0 < positions[2].0);
		assert_eq!(positions[0].1, positions[1].1);
		assert_eq!(positions[1].1, positions[2].1);
	}

	#[test]
	fn layout_layers_connected_tables_left_to_right() {
		let a = with_pk(table("a", &[("id", "INTEGER")]), &["id"]);
		let b = with_pk(
			with_fk(table("b", &[("id", "INTEGER"), ("a_id", "INTEGER")]), &["a_id"], "a", &["id"]),
			&["id"],
		);
		let c = with_pk(
			with_fk(table("c", &[("id", "INTEGER"), ("b_id", "INTEGER")]), &["b_id"], "b", &["id"]),
			&["id"],
		);
		let schema = schema_with(&[("main", vec![a, b, c])]);
		let diagram = Diagram::from_schema(&schema);
		let positions = diagram.layout();

		// a -> b -> c: BFS layers put them left to right.
		assert!(positions[0].0 < positions[1].0, "a left of b");
		assert!(positions[1].0 < positions[2].0, "b left of c");
	}

	#[test]
	fn layout_wraps_many_disconnected_tables() {
		let mut tables = Vec::new();
		for i in 0..10 {
			tables.push(table(&format!("t{i}"), &[("id", "INTEGER")]));
		}
		let schema = schema_with(&[("main", tables)]);
		let diagram = Diagram::from_schema(&schema);
		let positions = diagram.layout();
		let (first_x, first_y) = positions[0];
		assert_eq!(positions.len(), 10);
		assert!(positions.iter().any(|&(x, y)| x == first_x && y > first_y));
	}
}
