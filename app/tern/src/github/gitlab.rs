//! GitLab merge requests, read through `glab` as the pull requests GitHub
//! blocks show.
//!
//! [`fetch`] answers the queries a merge request's pages ask: GraphQL for
//! the lists, a merge request and its project; REST for its timeline,
//! review comments, diff and files. GitLab's states become GitHub's words
//! ([`super::model`]), so the views draw both alike.
//!
//! [`hosts`] are the GitLab servers `glab` is signed in to: gitlab.com and
//! self-hosted ones.

use std::{fmt::Write as _, path::PathBuf};

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use yaml_rust::{Yaml, YamlLoader};

use super::{
	diff,
	model::{
		Actor, AutoMerge, Check, Comment, Commit, CommitAuthor, Dismissal, Event, FileChange, Found,
		GitPerson, HeadRepo, Item, Label, Milestone, Pull, Reference, Rename, RepoInfo, RepoRef,
		Review, ReviewComment, ReviewRequest, epoch, nullable,
	},
	query::{Data, Fail, Nodes, PAGE, PageInfo, Query, Source, Title, json, pages},
	target::{MergeRequestFilter, Repo, State},
};

/// The GitLab hosts `glab` is signed in to, in lower case: from its
/// `config.yml`, or fixture `glab.yml`.
pub fn hosts(source: &Source) -> Vec<String> {
	let files = match source {
		Source::Off => return Vec::new(),
		Source::Gh => config_files(),
		Source::Fixtures(dir) => vec![dir.join("glab.yml")],
	};
	files
		.iter()
		.find_map(|file| std::fs::read_to_string(file).ok())
		.map_or_default(|config| signed_in(&config))
}

/// Where `glab` looks for its configuration, first to last.
fn config_files() -> Vec<PathBuf> {
	let env = stencil_login::env::pane("glab", &[]);
	let var = |name: &str| match env.as_deref() {
		Some(env) => env
			.iter()
			.rev()
			.find(|(key, _)| key == name)
			.map(|(_, value)| PathBuf::from(value)),
		None => std::env::var_os(name).map(PathBuf::from),
	};
	if let Some(dir) = var("GLAB_CONFIG_DIR") {
		return vec![dir.join("config.yml")];
	}
	let home = var("HOME").or_else(|| var("USERPROFILE"));
	let under = |dir: &str| home.as_ref().map(|home| home.join(dir));
	[
		under(".config"),
		var("XDG_CONFIG_HOME"),
		under("Library/Application Support"),
		var("LOCALAPPDATA"),
	]
	.into_iter()
	.flatten()
	.map(|dir| dir.join("glab-cli").join("config.yml"))
	.collect()
}

/// The hosts `glab` configuration `config` holds a login for. `glab` lists
/// gitlab.com signed out too; a host under a path or without TLS has
/// addresses [`super::Target::parse_gitlab`] does not read.
fn signed_in(config: &str) -> Vec<String> {
	// `glab` tags some tokens so (`token: !!null glpat-…`), which reads as none.
	let Ok(docs) = YamlLoader::load_from_str(&config.replace("!!null ", "")) else {
		return Vec::new();
	};
	let Some(hosts) = docs.first().and_then(|doc| doc["hosts"].as_hash()) else {
		return Vec::new();
	};
	let set = |host: &Yaml, key: &str| host[key].as_str().is_some_and(|value| !value.is_empty());
	hosts
		.iter()
		.filter(|(_, host)| {
			let login = ["user", "token", "job_token"]
				.iter()
				.any(|key| set(host, key));
			let keyring = matches!(&host["use_keyring"], Yaml::Boolean(true))
				|| host["use_keyring"].as_str() == Some("true");
			(login || keyring)
				&& !set(host, "subfolder")
				&& host["api_protocol"].as_str() != Some("http")
		})
		.filter_map(|(name, _)| Some(name.as_str()?.to_ascii_lowercase()))
		.collect()
}

/// Asks `source` `query` about a project on a GitLab host.
///
/// # Errors
///
/// [`Fail`] when `glab` is missing, signed out or failed, its answer did
/// not read, or no block shows `query` for GitLab (issues, pipelines).
pub fn fetch(source: &Source, query: &Query) -> Result<Data, Fail> {
	let project = Project { source, repo: query.repo() };
	match query {
		Query::Repo(_) => project.info().map(Data::Repo),
		Query::Search { pulls: true, state, query, after, .. } => project
			.list(*state, &MergeRequestFilter::parse(query), after.as_deref())
			.map(Data::Found),
		Query::Pull(_, number) => project
			.merge_request(*number)
			.map(|pull| Data::Pull(Box::new(pull))),
		Query::Timeline(_, number) => project.timeline(*number).map(Data::Timeline),
		Query::ReviewComments(_, number) => {
			project.review_comments(*number).map(Data::ReviewComments)
		},
		Query::Diff(_, number) => Ok(Data::Diff(diff::parse(&project.patch(*number)?))),
		Query::File { path, at, .. } => {
			let out = project.rest(
				&format!("repository/files/{}/raw?ref={at}", segment(path)),
				&format!("contents/{path}"),
			)?;
			Ok(Data::File(String::from_utf8_lossy_owned(out)))
		},
		Query::Search { pulls: false, .. }
		| Query::Issue(..)
		| Query::Runs(..)
		| Query::Workflows(_)
		| Query::Run(..)
		| Query::Log { .. } => Err(Fail::Unavailable),
	}
}

/// `text` as one segment of an API path (`group%2Fname`); `glab` would fill
/// in a `:name` left in it.
fn segment(text: &str) -> String {
	let mut url = url::Url::parse("https://gitlab.com").expect("a constant URL");
	url.path_segments_mut()
		.expect("an https URL has a path")
		.push(text);
	url.path()[1..].replace(':', "%3A")
}

/// A project and where its answers come from.
struct Project<'a> {
	/// Where answers come from.
	source: &'a Source,
	/// The project.
	repo:   &'a Repo,
}

impl Project<'_> {
	/// The answer at REST `path` below the project, or fixture `file`.
	fn rest(&self, path: &str, file: &str) -> Result<Vec<u8>, Fail> {
		let path = format!("projects/{}/{path}", segment(&self.repo.to_string()));
		let args = ["api", "--hostname", &self.repo.host, "--paginate", &path];
		self.source.call(self.repo, &args, None, file)
	}

	/// Every row of the list at REST `path` below merge request `number`, or
	/// of fixture `<name>-<number>.json`.
	fn rows<T: DeserializeOwned>(
		&self,
		number: u64,
		path: &str,
		name: &str,
	) -> Result<Vec<T>, Fail> {
		let path = format!("merge_requests/{number}/{path}?per_page=100");
		pages(&self.rest(&path, &format!("{name}-{number}.json"))?)
	}

	/// The project part of GraphQL `query`'s answer, or of fixture `file`'s.
	fn graphql<T: DeserializeOwned>(
		&self,
		query: &str,
		mut variables: Value,
		file: &str,
	) -> Result<Answer<T>, Fail> {
		variables["path"] = json!(self.repo.to_string());
		let body = json!({ "query": query, "variables": variables }).to_string();
		let args = ["api", "--hostname", &self.repo.host, "graphql", "--input", "-"];
		let out = self
			.source
			.call(self.repo, &args, Some(body.as_bytes()), file)?;
		let reply: Reply<T> = json(&out)?;
		reply.data.ok_or_else(|| {
			let why: Vec<String> = reply.errors.into_iter().map(|e| e.message).collect();
			Fail::Gh(why.join("\n"))
		})
	}

	/// The failure of a page that is not there, or not for this login.
	fn missing(&self) -> Fail {
		Fail::Gh(format!("{} on {}: not found", self.repo, self.repo.host))
	}

	/// The project as the signed-in user sees it, without what only changes
	/// need.
	fn info(&self) -> Result<RepoInfo, Fail> {
		let answer: Answer<ProjectFacts> = self.graphql(PROJECT_QUERY, json!({}), "project.json")?;
		let facts = answer.project.ok_or_else(|| self.missing())?;
		Ok(RepoInfo {
			viewer: answer.current_user.unwrap_or_default().login,
			private: facts.visibility != "public",
			description: facts.description.unwrap_or_default(),
			default_branch: facts
				.repository
				.and_then(|r| r.root_ref)
				.unwrap_or_default(),
			..RepoInfo::default()
		})
	}

	/// The page after cursor `after` of the merge requests in `state` that
	/// `filter` keeps, newest first.
	fn list(
		&self,
		state: State,
		filter: &MergeRequestFilter,
		after: Option<&str>,
	) -> Result<Found, Fail> {
		let person = |login: &Option<String>| match login.as_deref() {
			Some("@me") => self.info().map(|info| Some(json!(info.viewer))),
			login => Ok(login.map(|login| json!(login.trim_start_matches('@')))),
		};
		let mut variables = json!({ "after": after });
		let mut declared = String::new();
		let mut arguments = String::new();
		for (name, kind, value) in [
			("labels", "[String!]", (!filter.labels.is_empty()).then(|| json!(filter.labels))),
			("authorUsername", "String", person(&filter.author)?),
			("assigneeUsername", "String", person(&filter.assignee)?),
			("reviewerUsername", "String", person(&filter.reviewer)?),
			("search", "String", (!filter.search.is_empty()).then(|| json!(filter.search))),
		] {
			if let Some(value) = value {
				let _ = write!(declared, ", ${name}: {kind}");
				let _ = write!(arguments, ", {name}: ${name}");
				variables[name] = value;
			}
		}
		let state = state.gitlab();
		let query = format!(
			"query($path: ID!, $after: String{declared}) {{ project(fullPath: $path) {{
  found: mergeRequests(state: {state}, sort: CREATED_DESC, first: {PAGE}, after: \
			 $after{arguments}) {{ count pageInfo {{ hasNextPage endCursor }} nodes {{ {ITEM_FIELDS} \
			 }} }}
  open: mergeRequests(state: opened{arguments}) {{ count }}
  closed: mergeRequests(state: closed{arguments}) {{ count }}
}} }}"
		);
		let answer = self.graphql(&query, variables, &format!("merge-requests-{state}.json"))?;
		let Lists { found, open, closed } = answer.project.ok_or_else(|| self.missing())?;
		Ok(Found {
			items:  found.nodes.into_iter().map(ListedRequest::item).collect(),
			total:  found.count,
			open:   open.count,
			closed: closed.count,
			next:   found
				.page_info
				.has_next_page
				.then_some(found.page_info.end_cursor)
				.flatten(),
		})
	}

	/// Merge request `number`.
	fn merge_request(&self, number: u64) -> Result<Pull, Fail> {
		let file = format!("merge-request-{number}.json");
		let mut request: MergeRequest =
			self.request_fields(number, REQUEST_FIELDS, json!({}), &file)?;
		for page in 2.. {
			let Some(cursors) = request.lists.next() else {
				break;
			};
			let file = format!("merge-request-{number}-{page}.json");
			let more: RequestLists = self.request_fields(number, "", cursors, &file)?;
			request.lists.append(more);
		}
		let mut pull = request.pull(self.repo, number);
		// The issues it closes are an extra: the page shows without them.
		let closes: Vec<ClosedIssue> = self
			.rows(number, "closes_issues", "closes-issues")
			.unwrap_or_default();
		pull.closing_issues_references = closes
			.into_iter()
			.map(|issue| {
				let project = issue
					.web_url
					.strip_prefix(&self.repo.host_url(""))
					.and_then(|path| path.split_once("/-/"))
					.map(|(project, _)| project.to_owned());
				Reference {
					number:     issue.iid,
					repository: project
						.map(|path| RepoRef { name_with_owner: Some(path), ..RepoRef::default() }),
					url:        issue.web_url,
				}
			})
			.collect();
		Ok(pull)
	}

	/// `fields` of merge request `number` and its lists' pages after the
	/// cursors in `variables` ([`RequestLists`]), or fixture `file`.
	fn request_fields<T: DeserializeOwned>(
		&self,
		number: u64,
		fields: &str,
		mut variables: Value,
		file: &str,
	) -> Result<T, Fail> {
		let query = format!(
			"query($path: ID!, $number: String!, $commits: String, $notes: String, $jobs: String) {{
  project(fullPath: $path) {{ mergeRequest(iid: $number) {{ {fields} {LIST_FIELDS} }} }}
}}"
		);
		variables["number"] = json!(number.to_string());
		let answer: Answer<Holder<T>> = self.graphql(&query, variables, file)?;
		answer
			.project
			.and_then(|project| project.merge_request)
			.ok_or_else(|| self.missing())
	}

	/// The page of comment `note` on merge request `number`.
	fn note_url(&self, number: u64, note: u64) -> String {
		self
			.repo
			.page(format_args!("merge_requests/{number}#note_{note}"))
	}

	/// Merge request `number`'s discussions.
	fn discussions(&self, number: u64) -> Result<Vec<Discussion>, Fail> {
		self.rows(number, "discussions", "discussions")
	}

	/// The commits merge request `number` came to.
	fn commits(&self, number: u64) -> Result<RequestCommits, Fail> {
		json(&self.rest(&format!("merge_requests/{number}"), &format!("commits-of-{number}.json"))?)
	}

	/// Merge request `number`'s diff, as git prints it.
	fn patch(&self, number: u64) -> Result<Vec<u8>, Fail> {
		self.rest(
			&format!("merge_requests/{number}/raw_diffs"),
			&format!("merge-request-{number}.diff"),
		)
	}

	/// Merge request `number`'s timeline, oldest first: GitLab keeps its
	/// commits, comments and each kind of change apart.
	fn timeline(&self, number: u64) -> Result<Vec<Event>, Fail> {
		let merged = self.commits(number)?.merged();
		let mut events: Vec<Event> = Vec::new();
		let commits: Vec<PushedCommit> = self.rows(number, "commits", "commits")?;
		// Newest first, which the sort keeps for those of the same second.
		events.extend(commits.into_iter().rev().map(PushedCommit::event));
		for discussion in self.discussions(number)? {
			let on_diff = discussion.on_diff();
			for (i, note) in discussion.notes.into_iter().enumerate() {
				if note.system {
					events.extend(note.activity());
				} else if !on_diff {
					let url = self.note_url(number, note.id);
					events.push(Event {
						html_url: Some(url),
						body: Some(note.body.clone()),
						..note.by("commented")
					});
				} else if i == 0 {
					// Its text shows as the review's thread.
					events.push(note.review("commented"));
				}
			}
		}
		for (path, name) in [
			("resource_label_events", "label-events"),
			("resource_milestone_events", "milestone-events"),
		] {
			let changes: Vec<Change> = self.rows(number, path, name)?;
			events.extend(changes.into_iter().filter_map(Change::event));
		}
		let states: Vec<StateChange> = self.rows(number, "resource_state_events", "state-events")?;
		events.extend(states.into_iter().map(|change| Event {
			commit_id: (change.state == "merged").then(|| merged.clone()).flatten(),
			event: change.state,
			actor: change.user,
			created_at: Some(change.created_at),
			..Event::default()
		}));
		events.sort_by_cached_key(|e| e.when().and_then(epoch));
		strike_withdrawn(&mut events);
		Ok(events)
	}

	/// The comments on merge request `number`'s diff.
	fn review_comments(&self, number: u64) -> Result<Vec<ReviewComment>, Fail> {
		let mut discussions = self.discussions(number)?;
		discussions.retain(Discussion::on_diff);
		if discussions.is_empty() {
			return Ok(Vec::new());
		}
		let head = self.commits(number)?.sha;
		// The code around a comment is an extra: it shows without.
		let patch = self.patch(number).unwrap_or_default();
		let files = stencil_diff::patch::parse_patch_bytes(&patch);
		let mut out = Vec::new();
		for discussion in discussions {
			let mut notes = discussion.notes.into_iter().filter(|note| !note.system);
			let Some(root) = notes.next() else { continue };
			let Some(place) = &root.position else {
				continue;
			};
			let comment =
				|note: &Note| place.comment(note, head.as_deref(), self.note_url(number, note.id));
			let first = ReviewComment {
				pull_request_review_id: Some(root.id),
				// An outdated comment's lines are another diff's.
				diff_hunk: (place.head_sha == head)
					.then(|| place.hunk(&files))
					.flatten()
					.unwrap_or_default(),
				..comment(&root)
			};
			out.push(first);
			out.extend(notes.map(|note| ReviewComment {
				pull_request_review_id: Some(root.id),
				in_reply_to_id: Some(root.id),
				..comment(&note)
			}));
		}
		Ok(out)
	}
}

/// The GraphQL query behind [`Query::Repo`].
const PROJECT_QUERY: &str = "query($path: ID!) {
  currentUser { username }
  project(fullPath: $path) { description visibility repository { rootRef } }
}";

/// The fields of a merge request a list row reads ([`ListedRequest`]).
const ITEM_FIELDS: &str = "iid title webUrl state draft createdAt updatedAt closedAt mergedAt \
                           userNotesCount sourceBranch targetBranch detailedMergeStatus author { \
                           username } approvedBy(first: 1) { nodes { username } } labels(first: \
                           20) { nodes { title color description } } assignees { nodes { username \
                           } } milestone { title } headPipeline { status }";

/// What a merge request's page reads once ([`MergeRequest`]): only fields
/// GitLab's free edition has, within what it lets a signed-out reader ask
/// at once.
const REQUEST_FIELDS: &str = "
    title state draft description webUrl createdAt updatedAt closedAt mergedAt
    sourceBranch targetBranch diffHeadSha detailedMergeStatus conflicts autoMergeEnabled
    author { username } mergeUser { username } sourceProject { fullPath }
    milestone { title dueDate }
    labels(first: 50) { nodes { title color description } }
    assignees { nodes { username } }
    reviewers { nodes { username mergeRequestInteraction { reviewState } } }
    approvedBy { nodes { username } }
    diffStatsSummary { additions deletions fileCount }
    diffStats { path additions deletions }";

/// What it reads page by page ([`RequestLists`]).
const LIST_FIELDS: &str = "
    commits(first: 100, after: $commits) { pageInfo { hasNextPage endCursor } nodes {
      sha title description authoredDate authorName authorEmail author { username }
    } }
    notes(first: 100, after: $notes) { pageInfo { hasNextPage endCursor } nodes {
      id system body createdAt url author { username } position { positionType }
    } }
    headPipeline { status
      jobs(first: 100, after: $jobs, retried: false) { pageInfo { hasNextPage endCursor } nodes {
        name status allowFailure startedAt finishedAt webPath stage { name }
      } }
    }";

/// A GraphQL reply: its data, else what went wrong.
#[derive(Deserialize)]
#[serde(bound = "T: DeserializeOwned")]
struct Reply<T> {
	data:   Option<Answer<T>>,
	#[serde(default)]
	errors: Vec<GraphqlError>,
}

#[derive(Deserialize)]
struct GraphqlError {
	message: String,
}

/// A GraphQL answer about a project; `project` is `null` when it is missing
/// or hidden.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", bound = "T: DeserializeOwned")]
struct Answer<T> {
	current_user: Option<Actor>,
	project:      Option<T>,
}

/// [`PROJECT_QUERY`]'s project.
#[derive(Deserialize)]
struct ProjectFacts {
	description: Option<String>,
	visibility:  String,
	repository:  Option<Repository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
	root_ref: Option<String>,
}

/// A list page's project: the rows and how many match each state.
#[derive(Deserialize)]
struct Lists {
	found:  Connection,
	open:   Total,
	closed: Total,
}

#[derive(Deserialize)]
struct Total {
	count: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Connection {
	count:     u32,
	page_info: PageInfo,
	nodes:     Vec<ListedRequest>,
}

/// A merge request as a list row reads it ([`ITEM_FIELDS`]).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListedRequest {
	iid:                   String,
	title:                 String,
	web_url:               String,
	state:                 String,
	draft:                 bool,
	created_at:            String,
	updated_at:            String,
	closed_at:             Option<String>,
	merged_at:             Option<String>,
	#[serde(deserialize_with = "nullable")]
	user_notes_count:      u32,
	source_branch:         String,
	target_branch:         String,
	#[serde(deserialize_with = "nullable")]
	detailed_merge_status: String,
	author:                Option<Actor>,
	#[serde(deserialize_with = "nullable")]
	approved_by:           Nodes<Actor>,
	#[serde(deserialize_with = "nullable")]
	labels:                Nodes<Label>,
	#[serde(deserialize_with = "nullable")]
	assignees:             Nodes<Actor>,
	milestone:             Option<Title>,
	head_pipeline:         Option<PipelineStatus>,
}

#[derive(Deserialize)]
struct PipelineStatus {
	status: String,
}

impl ListedRequest {
	/// It as a list row.
	fn item(self) -> Item {
		let approved = !self.approved_by.nodes.is_empty();
		Item {
			pull: true,
			number: self.iid.parse().unwrap_or_default(),
			title: self.title,
			url: self.web_url,
			state: state(&self.state).to_owned(),
			draft: self.draft,
			author: self.author,
			created_at: self.created_at,
			updated_at: self.updated_at,
			closed_at: self.closed_at,
			merged_at: self.merged_at,
			labels: self.labels.nodes,
			assignees: self.assignees.nodes,
			comments: self.user_notes_count,
			review: decision(&self.detailed_merge_status, false, approved).to_owned(),
			checks: self
				.head_pipeline
				.and_then(|p| rollup(&p.status))
				.map(str::to_owned),
			head: self.source_branch,
			base: self.target_branch,
			milestone: self.milestone.map(|m| m.title),
			..Item::default()
		}
	}
}

/// GitHub's word for merge request state `state`.
fn state(state: &str) -> &'static str {
	match state {
		"merged" => "MERGED",
		"closed" => "CLOSED",
		_ => "OPEN",
	}
}

/// GitHub's review decision for a merge request with merge status `status`,
/// whether a reviewer requested changes, and whether anyone approved.
fn decision(status: &str, changes: bool, approved: bool) -> &'static str {
	if changes || status == "REQUESTED_CHANGES" {
		"CHANGES_REQUESTED"
	} else if status == "NOT_APPROVED" {
		"REVIEW_REQUIRED"
	} else if approved {
		"APPROVED"
	} else {
		""
	}
}

/// GitHub's rollup state for a pipeline's `status`; `None` for one that ran
/// nothing or waits for someone to start it.
fn rollup(status: &str) -> Option<&'static str> {
	match status {
		"SUCCESS" => Some("SUCCESS"),
		"FAILED" | "CANCELED" => Some("FAILURE"),
		"SKIPPED" | "MANUAL" => None,
		_ => Some("PENDING"),
	}
}

/// The project of a query about one merge request.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", bound = "T: DeserializeOwned")]
struct Holder<T> {
	merge_request: Option<T>,
}

/// A merge request's lists, as far as they were read ([`LIST_FIELDS`]).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RequestLists {
	#[serde(deserialize_with = "nullable")]
	commits:       Nodes<RequestCommit>,
	#[serde(deserialize_with = "nullable")]
	notes:         Nodes<RequestNote>,
	#[serde(deserialize_with = "nullable")]
	head_pipeline: Pipeline,
}

impl RequestLists {
	/// The cursors its next page starts after; `None` once all are whole.
	fn next(&self) -> Option<Value> {
		let (commits, notes, jobs) =
			(&self.commits.page_info, &self.notes.page_info, &self.head_pipeline.jobs.page_info);
		(commits.has_next_page || notes.has_next_page || jobs.has_next_page).then(|| {
			json!({
				"commits": commits.end_cursor,
				"notes": notes.end_cursor,
				"jobs": jobs.end_cursor,
			})
		})
	}

	/// Adds its next page.
	fn append(&mut self, more: Self) {
		self.commits.append(more.commits);
		self.notes.append(more.notes);
		self.head_pipeline.jobs.append(more.head_pipeline.jobs);
	}
}

/// A merge request ([`REQUEST_FIELDS`]).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MergeRequest {
	title:                 String,
	state:                 String,
	draft:                 bool,
	#[serde(deserialize_with = "nullable")]
	description:           String,
	web_url:               String,
	created_at:            String,
	updated_at:            String,
	closed_at:             Option<String>,
	merged_at:             Option<String>,
	source_branch:         String,
	target_branch:         String,
	#[serde(deserialize_with = "nullable")]
	diff_head_sha:         String,
	#[serde(deserialize_with = "nullable")]
	detailed_merge_status: String,
	conflicts:             bool,
	auto_merge_enabled:    bool,
	author:                Option<Actor>,
	merge_user:            Option<Actor>,
	source_project:        Option<SourceProject>,
	milestone:             Option<Milestone>,
	#[serde(deserialize_with = "nullable")]
	labels:                Nodes<Label>,
	#[serde(deserialize_with = "nullable")]
	assignees:             Nodes<Actor>,
	#[serde(deserialize_with = "nullable")]
	reviewers:             Nodes<Reviewer>,
	#[serde(deserialize_with = "nullable")]
	approved_by:           Nodes<Actor>,
	#[serde(deserialize_with = "nullable")]
	diff_stats_summary:    DiffStats,
	#[serde(deserialize_with = "nullable")]
	diff_stats:            Vec<FileChange>,
	#[serde(flatten)]
	lists:                 RequestLists,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourceProject {
	full_path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reviewer {
	username:                  String,
	merge_request_interaction: Option<Interaction>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Interaction {
	review_state: Option<String>,
}

impl Reviewer {
	/// GitHub's state of their latest review; `None` while they owe one.
	fn verdict(&self) -> Option<&'static str> {
		match self
			.merge_request_interaction
			.as_ref()?
			.review_state
			.as_deref()?
		{
			"APPROVED" => Some("APPROVED"),
			"REQUESTED_CHANGES" => Some("CHANGES_REQUESTED"),
			"REVIEWED" => Some("COMMENTED"),
			_ => None,
		}
	}
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct DiffStats {
	additions:  u32,
	deletions:  u32,
	file_count: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RequestCommit {
	sha:           String,
	#[serde(deserialize_with = "nullable")]
	title:         String,
	#[serde(deserialize_with = "nullable")]
	description:   String,
	#[serde(deserialize_with = "nullable")]
	authored_date: String,
	#[serde(deserialize_with = "nullable")]
	author_name:   String,
	#[serde(deserialize_with = "nullable")]
	author_email:  String,
	author:        Option<Actor>,
}

impl RequestCommit {
	/// It as a pull request's commit.
	fn commit(self) -> Commit {
		Commit {
			oid:              self.sha,
			message_headline: self.title,
			message_body:     self.description,
			committed_date:   self.authored_date.clone(),
			authored_date:    self.authored_date,
			authors:          vec![CommitAuthor {
				login: self.author.unwrap_or_default().login,
				name:  self.author_name,
				email: self.author_email,
			}],
		}
	}
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RequestNote {
	id:         String,
	system:     bool,
	#[serde(deserialize_with = "nullable")]
	body:       String,
	created_at: String,
	#[serde(deserialize_with = "nullable")]
	url:        String,
	author:     Option<Actor>,
	/// Set for a comment on the diff.
	position:   Option<Value>,
}

#[derive(Deserialize, Default)]
struct Pipeline {
	#[serde(deserialize_with = "nullable")]
	status: String,
	#[serde(deserialize_with = "nullable")]
	jobs:   Nodes<PipelineJob>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PipelineJob {
	#[serde(deserialize_with = "nullable")]
	name:          String,
	#[serde(deserialize_with = "nullable")]
	status:        String,
	allow_failure: bool,
	started_at:    Option<String>,
	finished_at:   Option<String>,
	web_path:      Option<String>,
	stage:         Option<Stage>,
}

#[derive(Deserialize)]
struct Stage {
	#[serde(deserialize_with = "nullable")]
	name: String,
}

impl PipelineJob {
	/// It as a check on a commit of `repo`, its stage as the workflow; in a
	/// pipeline that waits for someone (`held`), later jobs may never run.
	fn check(self, repo: &Repo, held: bool) -> Check {
		let (status, conclusion) = match self.status.as_str() {
			"SUCCESS" => ("COMPLETED", "SUCCESS"),
			"FAILED" if self.allow_failure => ("COMPLETED", "NEUTRAL"),
			"FAILED" => ("COMPLETED", "FAILURE"),
			"CANCELED" => ("COMPLETED", "CANCELLED"),
			"SKIPPED" | "MANUAL" => ("COMPLETED", "SKIPPED"),
			"CREATED" if held => ("COMPLETED", "SKIPPED"),
			"RUNNING" | "CANCELING" => ("IN_PROGRESS", ""),
			_ => ("QUEUED", ""),
		};
		Check {
			kind: String::from("CheckRun"),
			name: self.name,
			workflow_name: self.stage.map_or_default(|stage| stage.name),
			status: status.to_owned(),
			conclusion: conclusion.to_owned(),
			started_at: self.started_at,
			completed_at: self.finished_at,
			details_url: self
				.web_path
				.map(|path| repo.host_url(path.trim_start_matches('/'))),
			..Check::default()
		}
	}
}

impl MergeRequest {
	/// It as pull request `number` of `repo`.
	fn pull(self, repo: &Repo, number: u64) -> Pull {
		let review = |login: &str, state: &str| Review {
			author: Some(Actor { login: login.to_owned(), ..Actor::default() }),
			state: state.to_owned(),
			..Review::default()
		};
		// Anyone may approve, asked or not.
		let approvers = &self.approved_by.nodes;
		let mut latest_reviews: Vec<Review> = approvers
			.iter()
			.map(|approver| review(&approver.login, "APPROVED"))
			.collect();
		let mut review_requests = Vec::new();
		for reviewer in &self.reviewers.nodes {
			if approvers.iter().any(|a| a.login == reviewer.username) {
				continue;
			}
			match reviewer.verdict() {
				Some(state) => latest_reviews.push(review(&reviewer.username, state)),
				None => review_requests.push(ReviewRequest {
					login: Some(reviewer.username.clone()),
					..ReviewRequest::default()
				}),
			}
		}
		let changes = latest_reviews
			.iter()
			.any(|r| r.state == "CHANGES_REQUESTED");
		let approved = !approvers.is_empty();
		let RequestLists { commits, notes, head_pipeline } = self.lists;
		let held = head_pipeline.status == "MANUAL";
		let (merge_state, mergeable) = merge_state(&self.detailed_merge_status, self.conflicts);
		let fork = self
			.source_project
			.filter(|source| source.full_path != repo.to_string());
		let (fork_owner, fork_name) = fork
			.as_ref()
			.and_then(|fork| fork.full_path.rsplit_once('/'))
			.unzip();
		Pull {
			number,
			title: self.title,
			state: state(&self.state).to_owned(),
			is_draft: self.draft,
			author: self.author,
			base_ref_name: self.target_branch,
			head_ref_name: self.source_branch,
			head_ref_oid: self.diff_head_sha,
			head_repository_owner: fork_owner
				.map(|login| Actor { login: login.to_owned(), ..Actor::default() }),
			head_repository: fork_name.zip(fork.as_ref()).map(|(name, fork)| HeadRepo {
				name:            name.to_owned(),
				name_with_owner: fork.full_path.clone(),
			}),
			is_cross_repository: fork.is_some(),
			merge_state_status: merge_state.to_owned(),
			mergeable: mergeable.to_owned(),
			review_decision: decision(&self.detailed_merge_status, changes, approved).to_owned(),
			created_at: self.created_at,
			updated_at: self.updated_at,
			closed_at: self.closed_at,
			merged_at: self.merged_at,
			// Who merged it, or set it to once it can be.
			auto_merge_request: self
				.auto_merge_enabled
				.then(|| AutoMerge { enabled_by: self.merge_user.clone(), ..AutoMerge::default() }),
			merged_by: self.merge_user,
			labels: self.labels.nodes,
			assignees: self.assignees.nodes,
			review_requests,
			// Due on a day; its noon is that day in every time zone near one.
			milestone: self.milestone.map(|milestone| Milestone {
				due: milestone.due.map(|day| format!("{day}T12:00:00Z")),
				..milestone
			}),
			url: self.web_url,
			body: self.description,
			additions: self.diff_stats_summary.additions,
			deletions: self.diff_stats_summary.deletions,
			changed_files: self.diff_stats_summary.file_count,
			files: self.diff_stats,
			// GitLab lists the newest first.
			commits: commits
				.nodes
				.into_iter()
				.rev()
				.map(RequestCommit::commit)
				.collect(),
			comments: notes
				.nodes
				.into_iter()
				.filter(|note| !note.system && note.position.is_none())
				.map(|note| Comment {
					id: note.id,
					author: note.author,
					body: note.body,
					created_at: note.created_at,
					url: note.url,
					..Comment::default()
				})
				.collect(),
			latest_reviews,
			status_check_rollup: head_pipeline
				.jobs
				.nodes
				.into_iter()
				.map(|job| job.check(repo, held))
				.collect(),
			..Pull::default()
		}
	}
}

/// GitHub's merge state and mergeability for GitLab's merge status
/// `status`; both empty while GitLab is still checking.
fn merge_state(status: &str, conflicts: bool) -> (&'static str, &'static str) {
	if conflicts || status == "CONFLICT" {
		return ("DIRTY", "CONFLICTING");
	}
	match status {
		"" | "CHECKING" | "UNCHECKED" | "PREPARING" | "APPROVALS_SYNCING" => ("", ""),
		"MERGEABLE" => ("CLEAN", "MERGEABLE"),
		"NEED_REBASE" => ("BEHIND", "MERGEABLE"),
		"DRAFT_STATUS" => ("DRAFT", "MERGEABLE"),
		_ => ("BLOCKED", "MERGEABLE"),
	}
}

/// An issue a merge request closes.
#[derive(Deserialize)]
struct ClosedIssue {
	iid:     u64,
	web_url: String,
}

/// The commits a merge request came to (REST `merge_requests/N`).
#[derive(Deserialize)]
struct RequestCommits {
	/// Its branch's tip.
	sha:               Option<String>,
	merge_commit_sha:  Option<String>,
	squash_commit_sha: Option<String>,
}

impl RequestCommits {
	/// The commit it became once merged: a fast-forward makes none.
	fn merged(self) -> Option<String> {
		self
			.merge_commit_sha
			.or(self.squash_commit_sha)
			.or(self.sha)
	}
}

/// A commit of a merge request (REST).
#[derive(Deserialize)]
struct PushedCommit {
	id:             String,
	message:        String,
	author_name:    String,
	author_email:   String,
	committed_date: String,
}

impl PushedCommit {
	/// It as a timeline entry.
	fn event(self) -> Event {
		Event {
			event: String::from("committed"),
			sha: Some(self.id),
			message: Some(self.message),
			author: Some(GitPerson {
				name:  self.author_name,
				email: self.author_email,
				date:  Some(self.committed_date),
			}),
			..Event::default()
		}
	}
}

/// A label or milestone added or removed.
#[derive(Deserialize)]
struct Change {
	id:         u64,
	action:     String,
	user:       Option<Actor>,
	created_at: String,
	label:      Option<Label>,
	milestone:  Option<Milestone>,
}

impl Change {
	/// It as a timeline entry; `None` once its label or milestone was
	/// deleted.
	fn event(self) -> Option<Event> {
		let event = match (&self.label, &self.milestone, self.action == "add") {
			(Some(_), _, true) => "labeled",
			(Some(_), _, false) => "unlabeled",
			(None, Some(_), true) => "milestoned",
			(None, Some(_), false) => "demilestoned",
			(None, None, _) => return None,
		};
		Some(Event {
			event: event.to_owned(),
			id: Some(self.id),
			label: self.label,
			milestone: self.milestone,
			actor: self.user,
			created_at: Some(self.created_at),
			..Event::default()
		})
	}
}

/// Marks each approval in `events`, oldest first, that its author took back
/// as dismissed.
fn strike_withdrawn(events: &mut [Event]) {
	for at in 0..events.len() {
		let (before, now) = events.split_at_mut(at);
		if now[0].event != "review_dismissed" {
			continue;
		}
		let approval = before
			.iter_mut()
			.rfind(|e| e.state.as_deref() == Some("approved") && e.actor == now[0].actor);
		if let Some(approval) = approval {
			approval.state = Some(String::from("dismissed"));
		}
	}
}

/// A merge request closed, reopened or merged.
#[derive(Deserialize)]
struct StateChange {
	state:      String,
	user:       Option<Actor>,
	created_at: String,
}

/// A comment and its answers, or one thing GitLab noted.
#[derive(Deserialize)]
struct Discussion {
	notes: Vec<Note>,
}

impl Discussion {
	/// Whether it is about the diff.
	fn on_diff(&self) -> bool {
		self
			.notes
			.first()
			.is_some_and(|note| note.position.is_some())
	}
}

/// A comment, or what GitLab wrote about a change (`system`).
#[derive(Deserialize)]
struct Note {
	id:         u64,
	#[serde(default, deserialize_with = "nullable")]
	body:       String,
	author:     Option<Actor>,
	created_at: String,
	system:     bool,
	position:   Option<Position>,
}

impl Note {
	/// Timeline entry `event` by its author.
	fn by(&self, event: &str) -> Event {
		Event {
			event: event.to_owned(),
			id: Some(self.id),
			actor: self.author.clone(),
			created_at: Some(self.created_at.clone()),
			..Event::default()
		}
	}

	/// Its author's review in `state`.
	fn review(&self, state: &str) -> Event {
		Event { state: Some(state.to_owned()), ..self.by("reviewed") }
	}

	/// What a system note tells, as the timeline entries GitHub has for it.
	/// GitLab writes them in English whatever the reader's language.
	fn activity(&self) -> Vec<Event> {
		let body = self.body.trim();
		match body {
			"approved this merge request" => return vec![self.review("approved")],
			"unapproved this merge request" => {
				let dismissed_review =
					Some(Dismissal { state: String::from("approved"), ..Dismissal::default() });
				return vec![Event { dismissed_review, ..self.by("review_dismissed") }];
			},
			"requested changes" => return vec![self.review("changes_requested")],
			"marked this merge request as **draft**" => return vec![self.by("convert_to_draft")],
			"marked this merge request as **ready**" => return vec![self.by("ready_for_review")],
			_ => {},
		}
		if body.starts_with("changed target branch ") {
			return vec![self.by("base_ref_changed")];
		}
		if let Some(rename) = rename(body) {
			return vec![Event { rename: Some(rename), ..self.by("renamed") }];
		}
		self.people(body)
	}

	/// The people note `body` assigns or asks (`requested review from @ada
	/// and @bob and removed review request for @eve`): one entry for those
	/// asked, one for those no longer.
	fn people(&self, body: &str) -> Vec<Event> {
		const STARTS: [&str; 4] = [
			"requested review from @",
			"removed review request for @",
			"assigned to @",
			"unassigned @",
		];
		if !STARTS.iter().any(|start| body.starts_with(start)) {
			return Vec::new();
		}
		let mut changes: Vec<(&str, Vec<&str>)> = Vec::new();
		for word in body.split_whitespace() {
			let event = match word {
				"requested" => "review_requested",
				"removed" => "review_request_removed",
				"assigned" => "assigned",
				"unassigned" => "unassigned",
				_ => {
					if let (Some(login), Some((_, people))) =
						(word.strip_prefix('@'), changes.last_mut())
					{
						people.push(login.trim_end_matches(','));
					}
					continue;
				},
			};
			changes.push((event, Vec::new()));
		}
		changes
			.into_iter()
			.map(|(event, people)| {
				let people = Some(Actor { login: people.join(", "), ..Actor::default() });
				if event.starts_with("review") {
					Event { requested_reviewer: people, ..self.by(event) }
				} else {
					Event { assignee: people, ..self.by(event) }
				}
			})
			.collect()
	}
}

/// The title change system note `body` tells: Markdown (`changed title from
/// **{-Fix-}** to **{+Fixed+}**`), or HTML on newer servers.
fn rename(body: &str) -> Option<Rename> {
	if let Some(html) = body.strip_prefix("<p>changed title from ") {
		let (from, to) = html.split_once("</code> to ")?;
		return Some(Rename { from: html_text(from), to: html_text(to) });
	}
	let (from, to) = body
		.strip_prefix("changed title from **")?
		.strip_suffix("**")?
		.split_once("** to **")?;
	Some(Rename {
		from: from.replace("{-", "").replace("-}", ""),
		to:   to.replace("{+", "").replace("+}", ""),
	})
}

/// The text of `html`, without its tags.
fn html_text(html: &str) -> String {
	let mut text = String::with_capacity(html.len());
	for (i, part) in html.split('<').enumerate() {
		text.push_str(match part.split_once('>') {
			Some((_, after)) if i > 0 => after,
			_ => part,
		});
	}
	text
		.replace("&lt;", "<")
		.replace("&gt;", ">")
		.replace("&quot;", "\"")
		.replace("&#39;", "'")
		.replace("&amp;", "&")
}

/// Where a comment sits on the diff.
#[derive(Deserialize)]
struct Position {
	new_path:   Option<String>,
	old_path:   Option<String>,
	/// Its line on the new side; `None` for a removed one.
	new_line:   Option<u32>,
	/// Its line on the old side; `None` for an added one.
	old_line:   Option<u32>,
	/// The branch's tip it was last found on.
	head_sha:   Option<String>,
	line_range: Option<LineRange>,
}

#[derive(Deserialize)]
struct LineRange {
	start: Line,
}

#[derive(Deserialize)]
struct Line {
	new_line: Option<u32>,
	old_line: Option<u32>,
}

impl Position {
	/// Its file.
	fn path(&self) -> &str {
		self
			.new_path
			.as_deref()
			.or(self.old_path.as_deref())
			.unwrap_or_default()
	}

	/// `note` as a comment here, at `url`; outdated unless the branch's tip
	/// is still `head`.
	fn comment(&self, note: &Note, head: Option<&str>, url: String) -> ReviewComment {
		let line = self.new_line.or(self.old_line);
		let start = self
			.line_range
			.as_ref()
			.and_then(|range| match self.new_line {
				Some(_) => range.start.new_line,
				None => range.start.old_line,
			})
			.filter(|&start| Some(start) != line);
		let current = self.head_sha.as_deref() == head;
		ReviewComment {
			id: note.id,
			user: note.author.clone(),
			body: note.body.clone(),
			path: self.path().to_owned(),
			line: line.filter(|_| current),
			original_line: line,
			start_line: start.filter(|_| current),
			original_start_line: start,
			side: Some(String::from(if self.new_line.is_some() {
				"RIGHT"
			} else {
				"LEFT"
			})),
			created_at: note.created_at.clone(),
			html_url: url,
			subject_type: Some(String::from(if line.is_some() { "line" } else { "file" })),
			..ReviewComment::default()
		}
	}

	/// The hunk of `files` it is in, ending at its line.
	fn hunk(&self, files: &[stencil_diff::patch::FilePatch<'_>]) -> Option<String> {
		use stencil_diff::patch::LineKind;

		let file = files
			.iter()
			.find(|file| file.path.as_deref() == Some(self.path().as_bytes()))?;
		let (hunk, end) = file.hunks.iter().find_map(|hunk| {
			let end = hunk.lines.iter().position(|line| match self.new_line {
				Some(_) => line.new == self.new_line,
				None => line.old.is_some() && line.old == self.old_line,
			})?;
			Some((hunk, end))
		})?;
		let mut out = String::from_utf8_lossy(hunk.header).trim_end().to_owned();
		for line in &hunk.lines[..=end] {
			out.push('\n');
			out.push(match line.kind {
				LineKind::Added => '+',
				LineKind::Removed => '-',
				LineKind::Context => ' ',
			});
			out.push_str(&String::from_utf8_lossy(line.text));
		}
		Some(out)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn hosts_are_the_ones_glab_holds_a_login_for() {
		let config = "
hosts:
    gitlab.com:
        api_protocol: https
    Git.Example.com:
        token: secret
    tagged.example.com:
        token: !!null secret
    keyring.example.com:
        use_keyring: \"true\"
    below.example.com:
        user: ada
        subfolder: gitlab
    plain.example.com:
        user: ada
        api_protocol: http
";
		assert_eq!(signed_in(config), [
			"git.example.com",
			"tagged.example.com",
			"keyring.example.com"
		]);
		assert!(signed_in("hosts: [").is_empty(), "a broken file names none");
	}

	/// The example project's answer to the query `ask` makes for it.
	fn example<T: super::super::Answer + Clone>(ask: impl Fn(Repo) -> Query) -> T {
		let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/goldens/fixtures/github");
		let hosts = [String::from("gitlab.example.com")];
		let repo = Repo::from_remote("https://gitlab.example.com/apps/web/shop.git", &hosts)
			.expect("a project");
		let data = fetch(&Source::Fixtures(fixtures.into()), &ask(repo)).expect("an answer");
		T::of(&data).expect("its kind").clone()
	}

	#[test]
	fn lists_longer_than_a_page_are_read_whole() {
		let pull: Pull = example(|repo| Query::Pull(repo, 12));
		let commits: Vec<&str> = pull.commits.iter().map(|c| &*c.message_headline).collect();
		assert_eq!(commits, ["Move the cart to the new session", "Test that the cart moves"]);
		assert_eq!(pull.comments.len(), 1, "a list that ended is not read again");
	}

	#[test]
	fn an_approval_taken_back_is_dismissed() {
		let mut events: Vec<Event> = [
			"approved this merge request",
			"unapproved this merge request",
			"approved this merge request",
		]
		.into_iter()
		.flat_map(activity)
		.collect();
		strike_withdrawn(&mut events);
		let states: Vec<Option<&str>> = events.iter().map(|e| e.state.as_deref()).collect();
		assert_eq!(states, [Some("dismissed"), None, Some("approved")]);
	}

	/// The system note `body`, as the timeline entries it becomes.
	fn activity(body: &str) -> Vec<Event> {
		let note = json!({ "id": 1, "body": body, "created_at": "", "system": true });
		serde_json::from_value::<Note>(note)
			.expect("a note")
			.activity()
	}

	#[test]
	fn a_note_about_people_tells_who_was_asked_and_who_no_longer_is() {
		let told: Vec<(String, String)> =
			activity("requested review from @ada, @bo.b, and @cy and removed review request for @dee")
				.into_iter()
				.map(|e| (e.event, e.requested_reviewer.unwrap_or_default().login))
				.collect();
		assert_eq!(told, [
			("review_requested".to_owned(), "ada, bo.b, cy".to_owned()),
			("review_request_removed".to_owned(), "dee".to_owned()),
		]);
		assert!(activity("mentioned in commit abc by @ada").is_empty());
	}

	#[test]
	fn title_changes_read_in_both_spellings_gitlab_has() {
		for body in [
			"changed title from **{-Fix-} a <b> & c** to **{+Mend+} a <b> & c**",
			"<p>changed title from <code class=\"idiff\"><span class=\"deletion\">Fix</span> a \
			 &lt;b&gt; &amp; c</code> to <code class=\"idiff\"><span class=\"addition\">Mend</span> \
			 a &lt;b&gt; &amp; c</code></p>",
		] {
			let rename = rename(body).expect("a title change");
			assert_eq!((&*rename.from, &*rename.to), ("Fix a <b> & c", "Mend a <b> & c"), "{body}");
		}
	}
}
