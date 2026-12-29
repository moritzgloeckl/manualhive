// Response shapes of the Manual Hive JSON API (see crates/server/src/api).

export type Role = 'admin' | 'editor' | 'reader';

export interface User {
	id: number;
	username: string;
	display_name: string | null;
	role: Role;
	disabled: boolean;
	/** Used to link a provider sign-in (only when the provider verified it). */
	email: string | null;
	/** "My language only": search shows pages in this language only. */
	language_only: string | null;
	created_at: number;
	updated_at: number;
}

export interface SetupStatus {
	needs_setup: boolean;
}

export interface SessionResponse {
	user: User;
	languages?: string[];
}

/** How a request was authenticated (`lan`: the home-network virtual reader;
 * `trusted_header`: a sign-in proxy in front of Manual Hive). */
export type AuthMethod = 'session' | 'token' | 'lan' | 'trusted_header';

export interface Me {
	user: User;
	/** `reader_device`: signed in with a reader-device passkey (read-only, long-lived). */
	auth: { method: AuthMethod; reader_device?: boolean };
	/** The spaces this user can see, in space order. */
	spaces: SpaceView[];
}

/** What a space holds (admins only). */
export interface SpaceContents {
	devices: number;
	locations: number;
	documents: number;
	essentials: number;
	labels: number;
	nameplates: number;
}

/** A space as the caller sees it. */
export interface SpaceView {
	id: number;
	name: string;
	slug: string;
	sort: number;
	/** The caller's role there. */
	role: 'editor' | 'reader';
	contents?: SpaceContents;
	members?: number;
}

export interface Space {
	id: number;
	name: string;
	slug: string;
	sort: number;
}

/** A user's membership of one space. */
export interface Membership {
	space_id: number;
	role: 'editor' | 'reader';
}

/** What the login page offers. */
export interface SignInMethods {
	password: boolean;
	password_non_admins: boolean;
	oidc: { name: string } | null;
	passkeys: boolean;
	passkey_origin: string | null;
}

/** A WebAuthn ceremony: its id and the options for the browser (JSON form). */
export interface Ceremony {
	ceremony: string;
	options: { publicKey: Record<string, unknown> };
}

export interface PasskeyInfo {
	id: number;
	name: string;
	reader_device: boolean;
	created_at: number;
	last_used_at: number | null;
}

/** A linked provider (OIDC) account. */
export interface LinkedIdentity {
	id: number;
	user_id: number;
	issuer: string;
	subject: string;
	email: string | null;
	created_at: number;
	last_used_at: number | null;
}

export interface GroupRole {
	group: string;
	role: Role;
}

export interface SignInSettings {
	password: { non_admins: boolean };
	oidc: {
		enabled: boolean;
		name: string;
		issuer: string;
		client_id: string;
		scopes: string[];
		link_by_email: boolean;
		auto_provision: boolean;
		default_role: Role;
		groups_claim: string;
		group_roles: GroupRole[];
	};
	trusted_header: {
		enabled: boolean;
		user_header: string;
		name_header: string;
		auto_provision: boolean;
		default_role: Role;
	};
}

/** Manage › Sign-in as the server shows it (the client secret never comes back). */
export interface SignInView extends SignInSettings {
	has_client_secret: boolean;
	redirect_uri: string | null;
	public_url: string | null;
	trusted_proxies_configured: boolean;
	outbound_enabled: boolean;
}

/** `client_secret`: absent keeps the stored one, empty removes it. */
export interface SignInInput extends SignInSettings {
	client_secret?: string;
}

export interface SignInTest {
	ok: boolean;
	issuer: string;
	authorization_endpoint: string | null;
	token_endpoint: string | null;
	jwks_uri: string | null;
	keys: number;
	message: string | null;
}

/** LAN-trusted reader mode (admins). */
export interface LanReaderSettings {
	enabled: boolean;
	ranges: string[];
	hosts: string[];
}

export interface LanReaderView extends LanReaderSettings {
	warnings: string[];
	your_address: string;
	you_are_inside: boolean;
}

/** What a share link shares: one device, a location or a whole space. */
export type ShareTarget = { device: number } | { location: number } | { space: number };

/** A share link or a technician pass. */
export type ShareLinkKind = 'share' | 'technician';

/** A share link as its creators see it (never its secret). */
export interface ShareLink {
	id: number;
	space_id: number;
	scope: 'device' | 'location' | 'space';
	/** `technician`: a technician pass for one device. */
	kind: ShareLinkKind;
	/** The creator's note (technician passes only). */
	note: string | null;
	device_id: number | null;
	location_id: number | null;
	recipient: string;
	include_files: boolean;
	allow_download: boolean;
	created_by: number | null;
	creator: string | null;
	created_at: number;
	expires_at: number;
	revoked_at: number | null;
	view_count: number;
	last_view_at: number | null;
	status: 'active' | 'expired' | 'revoked';
}

export interface ShareLinkList {
	/** Share links are switched on (else the create form is hidden). */
	enabled: boolean;
	max_days: number;
	/** Longest expiry of a technician pass (days). */
	technician_max_days: number;
	/** Longest note on a technician pass (characters). */
	max_note_chars: number;
	links: ShareLink[];
}

export interface ShareLinkInput {
	device_id?: number;
	location_id?: number;
	space_id?: number;
	recipient: string;
	kind?: ShareLinkKind;
	/** Technician passes only. */
	note?: string;
	expires_in_days: number;
	include_files: boolean;
	allow_download: boolean;
}

export interface ShareLinkCreated {
	link: ShareLink;
	/** Shown this once. */
	secret: string;
	path: string;
	/** `null` when the server does not know an address guests can open. */
	url: string | null;
	/** Whether an admin saved the public address (Manage › Settings). */
	public_base_url_set: boolean;
}

export interface ShareLinkView {
	at: number;
	what: 'overview' | 'manual' | 'download';
	browser: string;
	os: string;
}

export interface ShareLinkViews {
	link: ShareLink;
	views: ShareLinkView[];
}

export interface ShareLinkSettings {
	enabled: boolean;
	/** What the newest restore revoked (GET only; null: never restored). */
	last_restore?: ShareLinkRestore | null;
}

/** A restore revokes every share link and technician pass of the backup. */
export interface ShareLinkRestore {
	/** UTC, ISO 8601. */
	at: string;
	share_links: number;
	technician_passes: number;
	expired: number;
}

/** The MCP server's settings: off by default. */
export interface McpSettings {
	enabled: boolean;
	/** Answer requests from the home network without a token (as the LAN guest). */
	lan_no_auth: boolean;
}

export interface McpView extends McpSettings {
	/** The address clients connect to. */
	endpoint: string;
	/** The home network's ranges (Settings › Home network). */
	lan_ranges: string[];
	warnings: string[];
	/** Inside the Home Assistant app: its own access for Assist. */
	home_assistant_app?: {
		/** Networks answered while the switch is off (with a token). */
		networks: string[];
		/** The app option assist_discovery. */
		discovery: boolean;
		/** Home Assistant was sent the address and token. */
		published: boolean;
		url: string | null;
	} | null;
}

export type TokenScope = 'api' | 'mcp' | 'mcp-write' | 'webdav' | 'home-assistant';

export type PdfFolderTarget = 'folder' | 'webdav';

export interface PdfFolderReport {
	files: number;
	written: number;
	removed: number;
	/** Stored files missing on the server. */
	missing: number;
	/** Other people's files at a path Manual Hive wanted. */
	conflicts: number;
	failed: number;
	problems: string[];
}

export interface PdfFolderStatus {
	running: boolean;
	last_run_at: number | null;
	last_success_at: number | null;
	error: string | null;
	/** The run waits for the admin's go-ahead. */
	needs_confirmation: 'list_missing' | 'other_library' | 'list_damaged' | 'mass_removal' | null;
	report: PdfFolderReport | null;
}

export interface PdfFolderView {
	dav_enabled: boolean;
	include_receipts: boolean;
	folder: string | null;
	remote_url: string | null;
	remote_username: string | null;
	dav_url: string;
	remote_password_set: boolean;
	/** The internet switch webdav_sync. */
	remote_allowed: boolean;
	folder_status: PdfFolderStatus;
	remote_status: PdfFolderStatus;
}

/** What is left out stays as it is; an empty text removes. */
export interface PdfFolderInput {
	dav_enabled?: boolean;
	include_receipts?: boolean;
	folder?: string;
	remote_url?: string;
	remote_username?: string;
	/** Write-only. */
	remote_password?: string;
}

export interface ApiToken {
	id: number;
	user_id: number;
	username: string;
	name: string;
	scope: string;
	prefix: string;
	created_at: number;
	last_used_at: number | null;
	expires_at: number | null;
	revoked_at: number | null;
}

/** A new token: the secret is in this response only. */
export interface CreatedToken extends ApiToken {
	token: string;
}

export interface Location {
	id: number;
	space_id: number;
	parent_id: number | null;
	name: string;
	sort: number;
}

export interface Brand {
	id: number;
	name: string;
	normalized: string;
}

export interface Device {
	id: number;
	space_id: number;
	location_id: number | null;
	brand_id: number | null;
	name: string;
	category: string | null;
	device_type: string | null;
	model: string | null;
	model_normalized: string | null;
	serial: string | null;
	purchase_date: string | null;
	price_cents: number | null;
	currency: string | null;
	seller: string | null;
	warranty_end: string | null;
	/** When the warranty began (the purchase date when unset). */
	warranty_start?: string | null;
	/** Extended warranty: provider, policy number, what it covers. */
	warranty_notes?: string | null;
	custom_fields: Record<string, unknown>;
	/** An emoji shown as the device icon. */
	icon_emoji?: string | null;
	/** The device photo in the store (`GET /api/devices/{id}/photo`). */
	photo_sha256?: string | null;
	photo_mime?: string | null;
	created_at: number;
	updated_at: number;
	/** The Home Assistant device it stands for. */
	ha_device_id?: string | null;
}

export type DocStatus = 'pending' | 'processing' | 'ready' | 'failed';

export interface Document {
	id: number;
	space_id: number;
	sha256: string;
	size: number;
	mime: string;
	original_filename: string;
	title: string | null;
	doc_type: string;
	source_url: string | null;
	retrieved_at: number | null;
	official: boolean;
	link_type: string | null;
	status: DocStatus;
	error: string | null;
	page_count: number | null;
	/** PDF document information (`Title`, `Author`, …). */
	pdf_metadata?: Record<string, unknown> | null;
	created_at: number;
	updated_at: number;
	/** Set when the watch folder or e-mail import created the document. */
	import?: ImportOrigin | null;
	/** `file` (a stored original) or `link` (a web manual or video). */
	kind?: DocKind;
	/** URL, notes, timestamps and snapshot of a link document. */
	link?: LinkInfo | null;
	/** The manual finder backend that proposed this document's URL. */
	found_by?: FinderSource | null;
	/** The document this one is a newer revision of. */
	previous_version_id?: number | null;
	/** A newer revision of this document exists ("newer version available"). */
	newer_version_id?: number | null;
	/** Where an imported or linked document came from, e.g. `paperless:12`. */
	external_ref?: string | null;
	/** The Paperless-ngx document a `paperless` document links to. */
	paperless?: PaperlessLink | null;
}

export interface PaperlessLink {
	paperless_id: number;
	/** The Paperless address it was linked from. */
	origin: string;
}

export type DocKind = 'file' | 'link' | 'paperless';

/** One timestamp of a video, with its deep link. */
export interface LinkTimestamp {
	seconds: number;
	label: string;
	/** "3:12" */
	time: string;
	/** Starts the video there. */
	url: string;
}

export interface LinkInfo {
	url: string;
	provider: 'youtube' | 'vimeo' | 'web';
	notes: string;
	timestamps: LinkTimestamp[];
	snapshot: { sha256: string; size: number; taken_at: number } | null;
}

/** A timestamp as sent: a time like "3:12" (or seconds). */
export interface TimestampInput {
	label: string;
	time?: string;
	seconds?: number;
}

/** `POST /api/links`. */
export interface LinkCreateInput {
	url: string;
	title?: string | null;
	notes?: string;
	timestamps?: TimestampInput[];
	doc_type?: 'web_manual' | 'video';
	device_id?: number;
	snapshot?: boolean;
}

/** `PUT /api/documents/{id}/link`. */
export interface LinkUpdateInput {
	url: string;
	title?: string | null;
	notes: string;
	timestamps: TimestampInput[];
	doc_type: 'web_manual' | 'video';
}

export interface LinkCreated {
	document: Document;
	created: boolean;
	device_id: number | null;
	/** Why the requested snapshot could not be saved (the link was). */
	snapshot_error: string | null;
}

/** `GET /api/share/{id}`: files shared to the app, waiting for import. */
export interface SharedFiles {
	id: string;
	title: string;
	text: string;
	url: string;
	files: { name: string; size: number; mime: string }[];
	rejected: RejectedFile[];
	expires_in_s: number;
}

/** Where an imported document came from. */
export interface ImportOrigin {
	source: ImportSourceName;
	/** "E-mail from x, subject y" / "Watch folder: Dishwasher/manual.pdf". */
	detail: string;
	/** A device name to suggest (the watch folder's subfolder). */
	device_hint: string | null;
}

export interface DeviceDetail extends Device {
	brand: string | null;
	documents: Document[];
	/** Pinned pages in display order. */
	pins: Pin[];
}

/** A document page pinned to a device with a title. */
export interface Pin {
	id: number;
	device_id: number;
	document_id: number;
	page_no: number;
	title: string;
	sort: number;
	created_by: number | null;
	created_at: number;
	updated_at: number;
}

export type CodeCardStatus = 'suggested' | 'confirmed' | 'hidden';

/** An error-code card: GET /api/devices/{id}/codes. */
export interface CodeCard {
	id: number;
	/** Set for a device's own cards; null for cards found in a manual. */
	device_id: number | null;
	document_id: number | null;
	page_no: number | null;
	/** As printed or typed. */
	code: string;
	/** Canonical comparison key (see `normalizeCode`). */
	code_key: string;
	meaning: string;
	remedy: string;
	status: CodeCardStatus;
	origin: 'extracted' | 'user';
	user_edited: boolean;
	lang: string | null;
	created_at: number;
	updated_at: number;
}

export interface CodeCardInput {
	code: string;
	meaning?: string;
	remedy?: string;
	document_id?: number | null;
	page_no?: number | null;
}

export interface CodeCardUpdate {
	code?: string;
	meaning?: string;
	remedy?: string;
	status?: CodeCardStatus;
	document_id?: number | null;
	page_no?: number | null;
}

export interface CodeDocRef {
	id: number;
	title: string;
}

export interface CodeIndexGroup {
	device: {
		id: number;
		name: string;
		brand: string | null;
		model: string | null;
		icon_emoji: string | null;
		photo_sha256: string | null;
	};
	favorite: boolean;
	/** Confirmed cards first, then suggested ones. */
	cards: (CodeCard & { document: CodeDocRef | null })[];
	/** Pages that mention the code (not already behind a card). */
	pages: { document: CodeDocRef; page: number; raw: string; lang: string | null }[];
	score: number;
}

/** GET /api/codes/{code}: where a code is explained, best guess first. */
export interface CodeIndex {
	query: string;
	key: string | null;
	devices: CodeIndexGroup[];
	other_pages: { document: CodeDocRef; page: number; raw: string; lang: string | null }[];
}

/**
 * A page note (document + page) or a device note (device only). `body` is
 * Markdown source: show it as text, never as HTML.
 */
export interface Note {
	id: number;
	device_id: number | null;
	document_id: number | null;
	page_no: number | null;
	body: string;
	author_id: number | null;
	author: string | null;
	created_at: number;
	updated_at: number;
}

// ------------------------------------------------- annotations

export type AnnotationKind = 'highlight' | 'note';

/** A box on the page, 0..1 from the top-left corner. */
export interface NormRect {
	x: number;
	y: number;
	w: number;
	h: number;
}

/** A highlight or sticky note (`/api/documents/{id}/annotations`). */
export interface Annotation {
	id: number;
	document_id: number;
	page_no: number;
	kind: AnnotationKind;
	/** The note's text (a highlight's comment): plain text, never HTML. */
	body: string;
	/** Visible to its author only. */
	private: boolean;
	author_id: number | null;
	author: string | null;
	/** Who last changed it, when that was not the author. */
	editor_id?: number | null;
	edited_by?: string | null;
	/** The highlighted words (a note: the word next to it). */
	quote: string;
	rects: NormRect[];
	x: number | null;
	y: number | null;
	/** The page was re-processed and the text was not found again. */
	approximate: boolean;
	mine: boolean;
	can_edit: boolean;
	created_at: number;
	updated_at: number;
}

export interface AnnotationList {
	can_create: boolean;
	annotations: Annotation[];
}

export type NewAnnotation =
	| {
			kind: 'highlight';
			page_no: number;
			from: number;
			to: number;
			quote?: string;
			body?: string;
			private?: boolean;
	  }
	| { kind: 'note'; page_no: number; x: number; y: number; body: string; private?: boolean };

export interface DeviceAnnotation extends Annotation {
	document_title: string;
	/** The document's page count now (null: not known yet). */
	document_pages?: number | null;
}

/** A chapter shortcut (`GET /api/documents/{id}/chapters`). */
export interface Chapter {
	id: number;
	title: string;
	page_no: number;
}

export interface TocEntry {
	id: number;
	parent_id: number | null;
	ord: number;
	level: number;
	title: string;
	page_no: number | null;
}

/** A word with its box, normalized 0..1 of the page, origin top-left. */
export interface WordBox {
	t: string;
	x: number;
	y: number;
	w: number;
	h: number;
}

export interface PageData {
	id: number;
	document_id: number;
	page_no: number;
	text: string;
	words: WordBox[];
	lang: string | null;
	has_text_layer: boolean;
	ocr: boolean;
	width_pt: number | null;
	height_pt: number | null;
	codes: { raw: string; normalized: string }[];
}

export interface MatchBox extends WordBox {
	kind: MatchKind;
}

export interface MatchesResponse {
	query: string;
	page_no: number;
	ocr: boolean;
	matches: MatchBox[];
}

/** Consecutive pages in one language (`lang` null: unknown). */
export interface LangRun {
	lang: string | null;
	from: number;
	to: number;
}

export interface DocumentDetail extends Document {
	devices: Device[];
	/** "DE p. 1–42, EN p. 43–84". */
	language_map: LangRun[];
	/** The source watch's last check. */
	source_watch?: SourceCheck | null;
}

// ------------------------------------------------- source watch

export type SourceOutcome = 'unchanged' | 'removed' | 'new_revision' | 'skipped' | 'error';

export interface SourceValidators {
	etag: string | null;
	last_modified: string | null;
	size: number | null;
}

export interface SourceCheck extends SourceValidators {
	document_id: number;
	url: string;
	remote: SourceValidators;
	last_checked: number | null;
	next_check: number;
	last_outcome: SourceOutcome | null;
	message: string | null;
	/** The current finding (removed or a new revision). */
	finding: 'removed' | 'new_revision' | null;
	finding_at: number | null;
	dismissed: boolean;
}

export interface SourceWatchItem {
	document_id: number;
	title: string;
	source_url: string;
	devices: { id: number; name: string }[];
	check: SourceCheck | null;
}

export interface SourceWatchList {
	/** The link_check outbound switch. */
	enabled: boolean;
	interval_days: number;
	items: SourceWatchItem[];
}

export interface SourceWatchSettings {
	interval_days: number;
}

// ------------------------------------------------- recall alerts

export type RecallSource = 'cpsc' | 'safety_gate';
export type RecallConfidence = 'strong' | 'likely' | 'possible';

/** An official recall notice (US CPSC or EU Safety Gate). */
export interface Recall {
	id: number;
	source: RecallSource;
	source_id: string;
	/** "U.S. CPSC", "European Commission – Safety Gate". */
	attribution: string;
	recall_date: string | null;
	title: string;
	brand: string;
	product: string;
	model: string;
	details: string;
	barcodes: string[];
	hazard: string;
	remedy: string;
	url: string | null;
}

/** A device and a recall the local matcher connected. */
export interface RecallMatch {
	id: number;
	device_id: number;
	device_name: string;
	space_id: number;
	status: 'suggested' | 'confirmed' | 'dismissed';
	confidence: RecallConfidence;
	basis: 'barcode' | 'model' | 'family';
	/** The notice's text that matched (highlighted). */
	matched: string[];
	/** Lowered: bought more than a year after the recall. */
	purchase_note: boolean;
	created_at: number;
	decided_at: number | null;
	recall: Recall;
}

export interface DeviceRecalls {
	can_review: boolean;
	items: RecallMatch[];
}

export interface RecallList {
	enabled: boolean;
	items: RecallMatch[];
}

export interface RecallSettings {
	cpsc: boolean;
	safety_gate: boolean;
}

export interface RecallSourceStatus {
	source: RecallSource;
	attribution: string;
	enabled: boolean;
	last_attempt_at: number | null;
	last_success_at: number | null;
	last_error: string | null;
	last_count: number;
	available: boolean;
}

export interface RecallStatus {
	enabled: boolean;
	settings: RecallSettings;
	running: boolean;
	/** A due check waits for document processing (at most two days). */
	waiting: boolean;
	last_run_at: number | null;
	next_run_at: number | null;
	stored: number;
	open_suggestions: number;
	sources: RecallSourceStatus[];
}

export interface RevisionImported {
	document: Document;
	created: boolean;
	same_content: boolean;
	previous_version_id: number;
}

export interface SynonymGroup {
	id: number;
	terms: string[];
	builtin: boolean;
	created_at: number;
	updated_at: number;
}

export interface Essential {
	id: number;
	space_id: number;
	title: string;
	body: string;
	location_id: number | null;
	document_id: number | null;
	page_no: number | null;
	sort: number;
	created_at: number;
	updated_at: number;
}

export interface Favorite {
	id: number;
	device_id: number | null;
	document_id: number | null;
	sort: number;
	created_at: number;
}

export interface Recent {
	id: number;
	device_id: number | null;
	document_id: number | null;
	page_no: number | null;
	viewed_at: number;
}

export interface Snippet {
	text: string;
	/** Half-open `[start, end)` ranges in Unicode code points. */
	highlights: [number, number][];
}

/**
 * How a page matched; `semantic`: by meaning only (hybrid search, no query
 * word on the page); `ai`: only in the page's AI-written text.
 */
export type MatchKind =
	'code' | 'phrase' | 'text' | 'stem' | 'synonym' | 'prefix' | 'fuzzy' | 'semantic' | 'ai';

/** Which AI-written text of a page matched. */
/**
 * `figure_labels`/`photo_labels`: labels printed in a picture nobody has
 * reviewed yet (readers see nothing else of it until an editor approves it).
 */
export type AiTextKind =
	| 'summary'
	| 'keywords'
	| 'question'
	| 'outline'
	| 'figure'
	| 'photo'
	| 'figure_labels'
	| 'photo_labels'
	| 'text';

export interface AiOrigin {
	kind: AiTextKind;
	/** The language the AI text is written in (empty when unknown). */
	lang: string;
	/** The figure the hit was found in: its box, normalized 0..1. */
	figure?: { id: number; x: number; y: number; w: number; h: number } | null;
}

export interface SearchHit {
	document: { id: number; title: string; kind?: DocKind; newer_version_id?: number | null };
	devices: { id: number; name: string }[];
	page: number;
	lang: string | null;
	score: number;
	snippet: Snippet;
	codes: string[];
	source: MatchKind;
	/** Set when the page was found in its AI-written text, not its own words. */
	ai?: AiOrigin | null;
}

export interface SearchGroup {
	document: { id: number; title: string; kind?: DocKind };
	pages: number[];
	best_score: number;
}

export interface SearchResponse {
	query: string;
	total: number;
	limit: number;
	offset: number;
	indexing: boolean;
	hits: SearchHit[];
	groups: SearchGroup[];
	/** The "My language only" filter applied, if any. */
	language_only: string | null;
	/** Matching pages hidden because they are in other languages. */
	hidden_other_languages: number;
}

export type DocType =
	| 'manual'
	| 'quick_guide'
	| 'service_manual'
	| 'spec_sheet'
	| 'warranty'
	| 'receipt'
	| 'parts_diagram'
	| 'installation'
	| 'safety'
	| 'web_manual'
	| 'video'
	| 'other';

/** Job counts by state. */
export interface Progress {
	queued: number;
	running: number;
	done: number;
	failed: number;
}

/** `GET /api/documents/{id}/status`. */
export interface DocumentStatus {
	document_id: number;
	status: DocStatus;
	error: string | null;
	page_count: number | null;
	/** Pages extracted so far. */
	pages: number;
	jobs: Progress;
	/** By stage: prepare, page_text, ocr, analyze (page stages: one job per page). */
	stages: Record<string, Progress>;
	pdfium_available: boolean;
	ocr_available: boolean;
}

export interface UploadedDocument extends Document {
	/** false when the same content was already in the library. */
	created: boolean;
}

export interface RejectedFile {
	filename: string;
	error: string;
	message: string;
}

/** `POST /api/documents`. */
export interface UploadResult {
	documents: UploadedDocument[];
	rejected: RejectedFile[];
}

export interface Suggestion {
	value: string;
	key: string;
	confidence: number;
	source: string;
	reason: string;
}

export interface Suggestions {
	brand?: Suggestion | null;
	model?: Suggestion | null;
	device_type?: Suggestion | null;
	doc_type?: Suggestion | null;
}

/** One field the AI read (smart import). */
export interface AiField {
	value: string;
	/**
	 * `fill`: the rules found nothing, the user may take it; `same`: the rules
	 * found the same; `differs`: the rules found something else (theirs wins);
	 * `unverified`: a number not in the text, never offered.
	 */
	status: 'fill' | 'same' | 'differs' | 'unverified';
}

/** What the AI read in an Inbox document or on a nameplate (editors only). */
export interface AiImportView {
	source: 'ai';
	brand: AiField | null;
	model: AiField | null;
	serial: AiField | null;
	device_type: AiField | null;
	doc_type: AiField | null;
	model_id: string;
	prompt_version: number;
	generated_at: number;
}

export interface InboxItem extends Document {
	suggestions: Suggestions;
	/** The AI's reading, editors only while smart import is on. */
	ai?: AiImportView | null;
	existing_device: { id: number; name: string } | null;
	/** A title to prefill (meaningful PDF title, else built from the cover and outline). */
	suggested_title?: string | null;
	/** The existing device the import source hinted at (subfolder name). */
	hinted_device?: { id: number; name: string } | null;
}

export interface InboxPage {
	items: InboxItem[];
	next_before: number | null;
	total: number;
}

/** Body of `POST /api/inbox/{id}/accept`: absent fields take the suggestion. */
export interface AcceptInput {
	device_id?: number;
	brand?: string;
	model?: string;
	device_type?: string;
	doc_type?: DocType;
	name?: string;
	location_id?: number;
	/** The document's title: absent keeps it, empty clears it. */
	title?: string;
}

export interface Accepted {
	device: Device;
	device_created: boolean;
	document: Document;
}

export interface UrlImportInput {
	url: string;
	device_id?: number;
	official?: boolean;
	doc_type?: DocType;
	link_type?: string;
	/** The finder backend that proposed the URL (kept as provenance). */
	found_by?: FinderSource;
}

// ------------------------------------------------ manual finder

export type FinderSource = 'gs1' | 'manufacturer' | 'manual_beagle' | 'eprel';

export interface FinderCandidate {
	source: FinderSource;
	source_detail: string;
	title: string;
	url: string;
	/** `gs1:instructions`, `gs1:quickStartGuide`, `gs1:pip` for GS1 links. */
	link_kind: string | null;
	content_type: string | null;
	size: number | null;
	languages: string[];
	/** From the manufacturer, vouched for by the configured source (not a QR code's own host). */
	official: boolean;
	/** Only a web page offers the file: never downloaded, open `page_url` instead. */
	link_only: boolean;
	page_url: string | null;
	link_type: string;
	doc_type: DocType;
}

export interface FinderSourceReport {
	source: FinderSource;
	status: 'ok' | 'empty' | 'error' | 'skipped';
	message: string | null;
	found: number;
}

export interface Gs1Code {
	gtin: string;
	ais: [string, string][];
	uri: string | null;
}

export interface FinderFound {
	candidates: FinderCandidate[];
	sources: FinderSourceReport[];
	gs1: Gs1Code | null;
	code_error: string | null;
}

export interface FinderQuery {
	code?: string;
	brand?: string;
	model?: string;
}

export interface CoverReading {
	brand: string | null;
	model: string | null;
	device_type: string | null;
	text: string;
	ocr_available: boolean;
}

export interface FinderAdapter {
	label: string;
	brands: string[];
	url: string;
	enabled: boolean;
}

export interface FinderSettings {
	gs1_resolver: string;
	adapters: FinderAdapter[];
	manual_beagle_url: string | null;
	eprel_url: string;
	eprel_key_set: boolean;
	manual_beagle_token_set: boolean;
}

export interface FinderSettingsInput {
	gs1_resolver?: string;
	adapters?: FinderAdapter[];
	manual_beagle_url?: string;
	eprel_url?: string;
	/** Write-only: absent keeps, empty removes. */
	eprel_key?: string;
	manual_beagle_token?: string;
}

export interface UrlImported {
	document: Document;
	created: boolean;
	device_id: number | null;
}

/** Device facts as sent to `POST/PUT /api/devices`. */
export interface DeviceInput {
	name: string;
	/** Where a new device goes; default: the chosen or first editable space. */
	space_id?: number;
	brand?: string | null;
	brand_id?: number | null;
	location_id?: number | null;
	category?: string | null;
	device_type?: string | null;
	model?: string | null;
	serial?: string | null;
	purchase_date?: string | null;
	warranty_end?: string | null;
	warranty_start?: string | null;
	warranty_notes?: string | null;
	seller?: string | null;
	price_cents?: number | null;
	currency?: string | null;
	custom_fields?: Record<string, unknown>;
	icon_emoji?: string | null;
}

/** Body of `PUT /api/documents/{id}` (replaces all three). */
export interface DocumentMetaInput {
	title: string | null;
	doc_type: DocType;
	source_url?: string | null;
	retrieved_at?: number | null;
	official?: boolean;
	link_type?: string | null;
}

export interface LocationInput {
	name: string;
	parent_id: number | null;
	sort: number;
}

export interface EssentialInput {
	title: string;
	body: string;
	location_id: number | null;
	document_id: number | null;
	page_no: number | null;
	sort: number;
}

export interface UserCreate {
	username: string;
	password: string;
	role: Role;
	display_name?: string;
	email?: string;
	/** Spaces and roles there; absent: the first space. */
	spaces?: Membership[];
}

export interface UserPatch {
	display_name?: string | null;
	email?: string | null;
	role?: Role;
	disabled?: boolean;
	password?: string;
}

export interface OutboundSettings {
	features: Record<string, boolean>;
	allow_private_network_imports: boolean;
	/** URL imports from manual aggregator sites (on by default). */
	allow_aggregator_imports: boolean;
}

export interface OutboundRequest {
	id: number;
	feature: string;
	method: string;
	host: string;
	url: string | null;
	status: number | null;
	error: string | null;
	bytes: number | null;
	duration_ms: number | null;
	user_id: number | null;
	started_at: number;
}

export interface LedgerPage {
	items: OutboundRequest[];
	next_before: number | null;
}

/** A QR sticker label (code like `7K2Q`) and what it points at. */
export interface Label {
	id: string;
	/** `device`, `page` (a pinned page) or null (unassigned). */
	target: 'device' | 'page' | null;
	/** The device itself, or the device the pinned page is on. */
	device_id: number | null;
	device_name: string | null;
	pin_id: number | null;
	pin_title: string | null;
	document_id: number | null;
	page_no: number | null;
	caption: string | null;
	created_at: number;
	updated_at: number;
}

export interface LabelInput {
	/** Create only: claim this (already printed) code. */
	id?: string;
	device_id?: number | null;
	pin_id?: number | null;
	caption?: string | null;
}

export interface PublicUrl {
	/** The address stickers encode, null until an admin sets it. */
	public_base_url: string | null;
	/** Derived from this request: to confirm, never used on its own. */
	suggested: string | null;
	/** Opened through Home Assistant Ingress (that address cannot be printed). */
	ingress: boolean;
}

export type StickerLayout = 'avery-l7160' | 'brother-ql-62';

/** `GET /api/export` (admins): the open-anywhere export. */
export interface ExportStatus {
	running: boolean;
	/** Exports include private annotations (admin's choice, off by default). */
	include_private_annotations?: boolean;
	last_started_at: number | null;
	last_finished_at: number | null;
	last_success_at: number | null;
	last_error: string | null;
	last_report: {
		devices: number;
		documents: number;
		pages: number;
		copied: number;
		missing: number;
	} | null;
}

/** `POST /api/export`. */
export interface ExportStarted extends ExportStatus {
	started: boolean;
}

/** `POST /api/backup` (admins): a backup ZIP ready for download. */
export interface BackupCreated {
	id: string;
	filename: string;
	bytes: number;
	manifest: { devices: number; documents: number; files: number; created_at: number };
}

// -------------------------------------- warranty and parts ----

export type AttachmentKind = 'receipt' | 'warranty_card' | 'nameplate';

/** A receipt, warranty card or nameplate photo of a device (`GET /api/attachments/{id}`). */
export interface Attachment {
	id: number;
	device_id: number;
	kind: AttachmentKind;
	sha256: string;
	mime: string;
	filename: string;
	size: number;
	created_at: number;
}

export type LogKind = 'fault' | 'repair' | 'maintenance';

/** A fault or repair of a device. */
export interface LogEntry {
	id: number;
	device_id: number;
	kind: LogKind;
	/** YYYY-MM-DD */
	date: string;
	description: string;
	cost_cents: number | null;
	currency: string | null;
	who: string | null;
	/** The maintenance task this entry records (kind `maintenance`). */
	task_id?: number | null;
	created_at: number;
	updated_at: number;
}

export interface LogInput {
	kind: LogKind;
	date: string;
	description: string;
	cost_cents?: number | null;
	currency?: string | null;
	who?: string | null;
}

export type ShoppingState = 'needed' | 'bought';

/** A consumable or spare part of a device. */
export interface Consumable {
	id: number;
	device_id: number;
	name: string;
	part_number: string | null;
	quantity: number;
	shop_url: string | null;
	last_replaced: string | null;
	interval_days: number | null;
	/** State on the shopping list (null: not on it). */
	shopping: ShoppingState | null;
	created_at: number;
	updated_at: number;
}

export interface ConsumableInput {
	name: string;
	part_number?: string | null;
	quantity?: number | null;
	shop_url?: string | null;
	last_replaced?: string | null;
	interval_days?: number | null;
}

export interface ShoppingGroup {
	device_id: number;
	device_name: string;
	items: Consumable[];
}

/** A device whose warranty ends soon (`GET /api/warranties`). */
export interface WarrantyEnding {
	device_id: number;
	name: string;
	warranty_end: string;
	days_left: number;
}

// ----------------------------------------------------------- maintenance

export type IntervalUnit = 'day' | 'week' | 'month' | 'year';

/** A recurring maintenance task of a device. */
export interface Task {
	id: number;
	device_id: number;
	title: string;
	every: number;
	unit: IntervalUnit;
	/** YYYY-MM-DD */
	next_due: string;
	/** YYYY-MM-DD */
	last_done: string | null;
	assignee_id: number | null;
	assignee_name: string | null;
	/** The manual page the task came from. */
	document_id: number | null;
	page_no: number | null;
	notes: string | null;
	source_key: string | null;
	created_at: number;
	updated_at: number;
}

export interface TaskInput {
	title: string;
	every: number;
	unit: IntervalUnit;
	next_due?: string | null;
	assignee_id?: number | null;
	document_id?: number | null;
	page_no?: number | null;
	notes?: string | null;
}

/** A task due soon or overdue (Home). */
export interface DueTask extends Task {
	device_name: string;
	/** Days from today (negative: overdue). */
	days_left: number;
}

/** A suggested task (from a manual page or the category preset) or consumable. */
export interface TaskSuggestion {
	key: string;
	kind: 'task' | 'consumable';
	source: 'page' | 'preset';
	title: string;
	every: number | null;
	unit: IntervalUnit | null;
	/** A usage-based interval as written ("after 30 cycles"). */
	usage: string | null;
	/** The source sentence, verbatim from the page. */
	quote: string | null;
	document_id: number | null;
	page_no: number | null;
	interval_days: number | null;
}

export interface PresetSummary {
	id: string;
	name: string;
	icon: string;
	pinned_pages: string[];
}

export interface TaskSuggestions {
	preset: PresetSummary | null;
	suggestions: TaskSuggestion[];
}

export interface Approval {
	key: string;
	title?: string;
	every?: number;
	unit?: IntervalUnit;
	next_due?: string | null;
	assignee_id?: number | null;
}

/** A category preset (`GET /api/presets`). */
export interface Preset {
	id: string;
	name: string;
	aliases: string[];
	icon: string;
	pinned_pages: string[];
	tasks: { key: string; title: string; every: number; unit: IntervalUnit }[];
	consumables: { key: string; name: string; interval_days?: number | null }[];
}

export interface Assignee {
	id: number;
	name: string;
}

// ------------------------------------------------------ notifications

export type NotifyKind = 'email' | 'ntfy' | 'gotify' | 'apprise' | 'webhook' | 'homeassistant';

/** Event categories a channel can carry. */
export type NotifyEvent =
	| 'reminder'
	| 'warranty'
	| 'link_rot'
	| 'recall'
	| 'document.imported'
	| 'document.processed'
	| 'document.failed';

/** A channel as admins see it: the secret is write-only (`secret_set`). */
export interface NotifyChannel {
	id: number;
	name: string;
	kind: NotifyKind;
	enabled: boolean;
	/** Kind-specific settings (url, topic, host, port, tls, from, username, tag). */
	config: Record<string, string | number>;
	secret_set: boolean;
	events: NotifyEvent[];
	subscribers: number;
	last_sent_at: number | null;
	last_error: string | null;
	created_at: number;
	updated_at: number;
}

export interface NotifyChannelInput {
	name: string;
	kind: NotifyKind;
	enabled?: boolean;
	config: Record<string, string | number>;
	secret?: string;
	events?: NotifyEvent[];
}

export interface NotifyChannelPatch {
	name?: string;
	enabled?: boolean;
	config?: Record<string, string | number>;
	/** A string replaces the secret, null clears it, absent keeps it. */
	secret?: string | null;
	events?: NotifyEvent[];
}

export interface NotifyTestResult {
	ok: boolean;
	error: string | null;
}

export interface NotifyDelivery {
	id: number;
	channel_id: number;
	channel_name: string;
	kind: NotifyKind;
	user_id: number | null;
	destination: string;
	event: string;
	title: string;
	body: string;
	status: 'pending' | 'sent' | 'failed';
	attempts: number;
	next_attempt_at: number;
	last_error: string | null;
	created_at: number;
	sent_at: number | null;
}

/** A personal channel and the signed-in user's opt-in. */
export interface UserChannel {
	channel_id: number;
	name: string;
	kind: NotifyKind;
	events: NotifyEvent[];
	subscribed: boolean;
	address: string | null;
}

// ------------------------------------------------------- import sources --

export type ImportSourceName = 'watch' | 'email';

/** An import source with settings and status (the password is write-only). */
export interface ImportSource {
	source: ImportSourceName;
	enabled: boolean;
	/** watch: dir?, interval_secs?; email: host, port, tls, username, mailbox,
	 * allowed_senders, after, move_to?, interval_secs, import_links. */
	config: Record<string, unknown>;
	secret_set: boolean;
	last_poll_at: number | null;
	last_success_at: number | null;
	last_error: string | null;
	imported: number;
	duplicates: number;
	failed: number;
	ignored: number;
	last_import_at: number | null;
	/** Watch folder only. */
	dir?: { path: string; from: 'env' | 'setting' | 'default' };
	/** E-mail only: the email_import internet switch. */
	switched_on?: boolean;
}

export interface ImportSourceInput {
	enabled: boolean;
	config: Record<string, unknown>;
	/** A string replaces the password, null clears it, absent keeps it. */
	secret?: string | null;
}

export interface ImportPollReport {
	ran: boolean;
	imported: number;
	duplicates: number;
	failed: number;
	ignored: number;
	waiting?: number;
	/** Watch folder: symbolic links seen (never followed). */
	links?: number;
	/** Watch folder: handled files that could not be moved away. */
	stuck?: number;
	error: string | null;
}

// ---------------------------------------------- nameplates ----

export type DraftStatus = 'pending' | 'ready' | 'failed';

/** The editable fields of a nameplate draft. */
export interface DraftFields {
	name?: string | null;
	brand?: string | null;
	model?: string | null;
	serial?: string | null;
	production_date?: string | null;
	device_type?: string | null;
}

/** A nameplate photo waiting for review (`GET /api/nameplates`). */
export interface NameplateDraft {
	id: number;
	space_id: number;
	sha256: string;
	size: number;
	filename: string;
	status: DraftStatus;
	error: string | null;
	ocr_text: string;
	/** Degrees clockwise the photo was turned for the best reading. */
	rotation: number;
	name: string | null;
	brand: string | null;
	model: string | null;
	serial: string | null;
	/** YYYY-MM when read from the plate. */
	production_date: string | null;
	device_type: string | null;
	edited: boolean;
	created_at: number;
	updated_at: number;
	/** Existing devices with the same model (and brand). */
	matches: { id: number; name: string; brand: string | null; model: string | null }[];
	/** The AI's reading of the plate, editors only while smart import is on. */
	ai?: AiImportView | null;
}

/** An AI extraction suggestion, editors only. */
export interface AiExtraction {
	source: 'ai';
	id: number;
	document_id: number;
	document_title: string;
	page_no: number;
	kind: 'code' | 'task' | 'part';
	key: string;
	fields: {
		code?: string;
		meaning?: string;
		remedy?: string;
		title?: string;
		every?: number | null;
		unit?: IntervalUnit | null;
		usage?: string | null;
		name?: string;
		part_number?: string | null;
	};
	/** The page's own words the item rests on. */
	quote: string;
	status: 'suggested' | 'accepted' | 'dismissed';
	result_id: number | null;
	model_id: string;
	prompt_version: number;
	generated_at: number;
	/**
	 * The rules' untouched card for the same code that this item would
	 * replace (the rules may have mis-read the row); `null` for a new item.
	 */
	replaces: {
		id: number;
		code: string;
		meaning: string;
		remedy: string;
		page_no: number | null;
	} | null;
}

/** `GET /api/devices/{id}/ai/extractions`. */
export interface AiExtractionList {
	enabled: boolean;
	items: AiExtraction[];
}

/** `POST /api/ai/extractions/{id}/accept`. */
export interface AiExtractionAccept {
	generated_at: number;
	device_id?: number;
	code?: string;
	meaning?: string;
	remedy?: string;
	/** The `replaces.id` of a code item that replaces the rules' card. */
	replaces?: number;
	title?: string;
	every?: number;
	unit?: IntervalUnit;
	name?: string;
	part_number?: string;
}

export interface NameplateList {
	drafts: NameplateDraft[];
	ocr_available: boolean;
}

export interface NameplatesUploaded {
	drafts: NameplateDraft[];
	rejected: { filename: string; error: string; message: string }[];
}

/** What accepting or merging a draft did. */
export interface NameplateFiled {
	device: Device;
	attachment: Attachment;
	created: boolean;
}

// ------------------------------------------------ print & handover

/** The admin's notes for the binder and the continuity kit. */
export interface HandoverSettings {
	household_name: string;
	binder_location: string;
	offline_copy_location: string;
	contacts: string;
	access: string;
	notes: string;
}

export type HandoverKind = 'binder' | 'bundle' | 'continuity';

export interface HandoverJobRequest {
	kind: HandoverKind;
	location_id?: number;
	device_id?: number;
	redact?: boolean;
	include_receipts?: boolean;
	/** Binder: a cheat sheet page after each device. */
	cheat_sheets?: boolean;
	base_url?: string;
}

/** A binder, bundle or kit being made (create-then-fetch). */
export interface HandoverJob {
	id: string;
	kind: HandoverKind;
	state: 'running' | 'done' | 'failed';
	done: number;
	total: number;
	created_at: number;
	filename: string | null;
	bytes: number | null;
	error: string | null;
}

// ------------------------------------------------------ Slim edition

/** `POST /api/devices/{id}/slim`. */
export interface SlimRequest {
	/** Languages to keep (ISO 639-1); empty or absent: the household's. */
	languages?: string[];
	/** Leave out generic safety pages (pinned pages always stay). */
	leave_out_safety?: boolean;
}

/** One page of a slim edition and where it comes from. */
export interface SlimPage {
	slim_page: number;
	document_id: number;
	page_no: number;
	pinned: boolean;
}

export interface SlimDocument {
	document_id: number;
	title: string;
	pages: number;
	kept: number;
	/** Kept original pages, e.g. "1–3, 7–62". */
	ranges: string;
	left_out_language: number;
	other_languages: string[];
	left_out_safety: number;
}

export type SlimLeftOutReason =
	| 'not_a_manual'
	| 'not_a_file'
	| 'not_processed'
	| 'safety_document'
	| 'no_pages_in_languages'
	| 'too_large';

/** What a finished slim edition holds: the page map as data. */
export interface SlimResult {
	device_id: number;
	languages: string[];
	leave_out_safety: boolean;
	front_pages: number;
	total_pages: number;
	pages: SlimPage[];
	documents: SlimDocument[];
	/**
	 * Documents not in it; `too_large` ones (over the per-job cap) carry
	 * their size and how many of their pinned pages went with them.
	 */
	left_out: {
		document_id: number;
		title: string;
		reason: SlimLeftOutReason;
		bytes?: number;
		pinned_pages?: number;
	}[];
	receipts_left_out: number;
}

/** A slim edition being made (create-then-fetch). */
export interface SlimJob extends Omit<HandoverJob, 'kind'> {
	kind: 'slim';
	result?: SlimResult;
}

// ------------------------------------------------ Paperless and Homebox

/** `GET /api/integrations`: what the Import page can offer. */
export interface IntegrationStatus {
	/** The `integrations` internet switch. */
	enabled: boolean;
	paperless: boolean;
	homebox: boolean;
	/** Home Assistant: address and access token set. */
	home_assistant: boolean;
}

export interface PaperlessSettings {
	url: string | null;
	token_set: boolean;
}

export interface PaperlessSettingsInput {
	url?: string;
	/** Write-only: absent keeps, empty removes. Needed again when the address changes. */
	token?: string;
}

export interface HomeboxSettings {
	url: string | null;
	username: string | null;
	password_set: boolean;
	token_set: boolean;
}

export interface HomeboxSettingsInput {
	url?: string;
	username?: string;
	/** Write-only: absent keeps, empty removes. */
	password?: string;
	token?: string;
}

export interface PaperlessDocument {
	id: number;
	title: string;
	created: string | null;
	document_type: string | null;
	tags: string[];
	original_file_name: string | null;
	mime_type: string | null;
	page_count: number | null;
	snippet: string;
	/** The Manual Hive document type it maps to. */
	doc_type: string;
	/** The library document made from it, if any. */
	in_library: number | null;
	/** That document is a link (no stored copy). */
	linked: boolean;
}

export interface PaperlessPage {
	count: number;
	page: number;
	has_more: boolean;
	results: PaperlessDocument[];
}

export interface IntegrationImported {
	document: Document;
	/** false when it was already in the library. */
	created: boolean;
}

export interface HomeboxItem {
	id: string;
	name: string;
	description: string | null;
	location: string | null;
	/** The device already made from it. */
	device_id: number | null;
	archived: boolean;
}

export interface HomeboxItemPage {
	total: number;
	page: number;
	has_more: boolean;
	items: HomeboxItem[];
}

export interface HomeboxAttachment {
	id: string;
	kind: string;
	title: string;
	mime_type: string | null;
	doc_type: string;
}

export interface HomeboxDraft {
	homebox_id: string;
	homebox_url: string;
	name: string;
	brand: string | null;
	model: string | null;
	serial: string | null;
	purchase_date: string | null;
	price_cents: number | null;
	currency: string | null;
	seller: string | null;
	warranty_end: string | null;
	warranty_notes: string | null;
	location: string | null;
	attachments: HomeboxAttachment[];
	location_id: number | null;
	/** The location does not exist yet and will be created. */
	new_location: boolean;
	/** A device was already made from this item. */
	device_id: number | null;
}

export interface HomeboxConfirmedItem {
	homebox_id: string;
	name: string;
	brand?: string | null;
	model?: string | null;
	serial?: string | null;
	purchase_date?: string | null;
	price_cents?: number | null;
	currency?: string | null;
	seller?: string | null;
	warranty_end?: string | null;
	warranty_notes?: string | null;
	location?: string | null;
	/** Attachment ids to import as documents. */
	attachments?: string[];
}

export interface HomeboxImportResult {
	created: { homebox_id: string; device_id: number; documents: number[]; errors: string[] }[];
	/** `device_id` is null for an item imported into a space you cannot see. */
	skipped: { homebox_id: string; device_id: number | null }[];
	locations_created: string[];
}

// ------------------------------------------------ Home Assistant

export interface HomeAssistantSettings {
	url: string | null;
	token_set: boolean;
	/** This server's id as the integration sees it. */
	instance_id: string;
}

export interface HomeAssistantSettingsInput {
	url?: string;
	/** Write-only: absent keeps, empty removes. Needed again when the address changes. */
	token?: string;
}

/** One Home Assistant device on the coverage page. */
export interface CoverageItem {
	/** Home Assistant's device id. */
	id: string;
	name: string | null;
	manufacturer: string | null;
	model: string | null;
	model_id: string | null;
	area: string | null;
	service: boolean;
	disabled: boolean;
	/** The device here it stands for. */
	device_id: number | null;
	device_name: string | null;
	matched: 'linked' | 'model' | null;
	manuals: number;
	has_manual: boolean;
}

export interface Coverage {
	ha_version: string | null;
	total: number;
	without_manual: number;
	ignored: number;
	skipped: number;
	devices: CoverageItem[];
}

export interface HaDeviceCreated {
	device: Device;
	location_created: string | null;
}

/** A sign-in recovery action run with `manualhive admin` (audit record). */
export interface RecoveryNotice {
	/** `reset-password` or `enable-password-login`. */
	action: string;
	username: string | null;
	/** UTC, ISO 8601. */
	at: string;
	/** Already written to the server log. */
	reported: boolean;
}

// ------------------------------------------------------------ AI

export type AiProviderKind = 'openai' | 'ollama' | 'anthropic';
export type AiRole = 'chat' | 'vision' | 'embedding';

export interface AiProvider {
	id: number;
	name: string;
	kind: AiProviderKind;
	base_url: string;
	options: { effort: string | null; structured_output: boolean; insecure_http_allowed: boolean };
	/** An API key is stored (it is never shown). */
	key_set: boolean;
	/** Requests to it leave the home network (a cloud service). */
	leaves_home_network: boolean;
	/**
	 * Its key would travel over plain http:// outside the home network and
	 * no admin allowed that: calls are refused until it is edited.
	 */
	key_blocked: boolean;
	created_at: number;
	updated_at: number;
}

export interface AiRoleModel {
	provider_id: number;
	model: string;
}

export interface AiBudget {
	/** Calls per day by queued jobs (0: no limit). */
	daily_requests: number;
	/** Tokens per day by queued jobs (0: no limit). */
	daily_tokens: number;
	concurrency: number;
	/** Calls per calendar month (UTC) by every AI feature, Ask included (0: no cap). */
	monthly_requests: number;
	/** Tokens per calendar month (UTC) by every AI feature (0: no cap). */
	monthly_tokens: number;
}

export interface AiSettings {
	/** The `ai` internet-access switch. */
	enabled: boolean;
	features: Record<string, boolean>;
	roles: Record<AiRole, AiRoleModel | null>;
	budget: AiBudget;
	paused: boolean;
	/** The hardware tier the setup wizard was finished for. */
	tier: AiTier | null;
	/** "Ask" shows the best pages without a generated answer. */
	ask_pages_only: boolean;
	/** The optional reranker of hybrid search (OpenAI-compatible `/v1/rerank`). */
	reranker: AiRoleModel | null;
	/** Longest side, in pixels, of a picture sent to the vision model. */
	vision_max_px: number;
	/** Most Ask answers a day (0: no cap). */
	ask_daily_cap: number;
	/** Ask answers written at once, for everyone. */
	ask_concurrency: number;
	/** Ask answers written today. */
	ask_answers_today: number;
	/** Questions per person and minute (0: no limit). */
	ask_per_minute: number;
	/** Days the AI usage, AI internet activity and Ask log rows are kept. */
	retention_days: number;
	/** Logged Ask questions kept at most. */
	ask_log_rows: number;
	providers: AiProvider[];
	defaults: {
		anthropic_model: string;
		anthropic_url: string;
		anthropic_version: string;
		efforts: string[];
		ollama_url: string;
		max_concurrency: number;
		vision_min_px: number;
		vision_max_px: number;
		max_ask_daily_cap: number;
		max_ask_concurrency: number;
		max_ask_per_minute: number;
		min_retention_days: number;
		max_retention_days: number;
		/** What an admin types to delete all AI data. */
		delete_phrase: string;
	};
}

export interface AiSettingsInput {
	enabled?: boolean;
	features?: Record<string, boolean>;
	roles?: Partial<Record<AiRole, AiRoleModel | null>>;
	budget?: Partial<AiBudget>;
	tier?: AiTier | null;
	ask_pages_only?: boolean;
	reranker?: AiRoleModel | null;
	vision_max_px?: number;
	ask_daily_cap?: number;
	ask_concurrency?: number;
	ask_per_minute?: number;
	retention_days?: number;
}

/** What "Delete all AI data" removed. */
export interface AiDeleteAllResult {
	/** Rows per AI table. */
	tables: Record<string, number>;
	/** AI rows of the internet activity log. */
	outbound: number;
	/** Cheat sheet edits of AI-derived lines. */
	cheat_sheet_edits: number;
	/** Per-day totals of this month's AI calls kept for the monthly cap. */
	usage_kept: number;
	/** Days whose count of Ask answers was kept for the daily answer cap. */
	answers_kept: number;
	/** AI is still on: it starts over in the background. */
	ai_enabled: boolean;
}

export interface AiProviderInput {
	name?: string;
	kind: AiProviderKind;
	base_url: string;
	/** Write-only. */
	api_key?: string;
	effort?: string;
	structured_output?: boolean;
	/** Send the key over plain http:// outside the home network anyway. */
	allow_insecure_http?: boolean;
}

export interface AiProviderUpdate {
	name?: string;
	base_url?: string;
	/** Absent keeps, `''` removes. */
	api_key?: string;
	effort?: string;
	structured_output?: boolean;
	allow_insecure_http?: boolean;
}

export interface AiTried {
	ok: boolean;
	model: string;
	reply: string | null;
	dimensions: number | null;
	tokens_in: number;
	tokens_out: number;
	duration_ms: number;
	error: string | null;
}

export interface AiTestResult {
	ok: boolean;
	models: string[];
	models_error: string | null;
	chat: AiTried | null;
	embed: AiTried | null;
	leaves_home_network: boolean;
}

// ------------------------------------------------ AI setup

export type AiTier = 'pi' | 'mini_pc' | 'gpu';

export interface AiGpu {
	vendor: 'nvidia' | 'amd' | 'intel' | 'other';
	name: string | null;
	vram_mib: number | null;
	usable: boolean;
}

export interface AiSuggestedModel {
	role: AiRole;
	name: string;
	size: string;
	license: string;
}

export interface AiRecommendation {
	tier: AiTier;
	features: Record<string, boolean>;
	ask_pages_only: boolean;
	models: AiSuggestedModel[];
	/** Any text or image model fits (7B and larger answer best). */
	any_model: boolean;
}

export interface AiThresholds {
	min_answer_params_b: number;
	min_generation_tps: number;
	min_prompt_tps: number;
	ask_prompt_tokens: number;
	max_ask_first_token_secs: number;
}

export interface AiHardware {
	hardware: {
		arch: string;
		cpu: string | null;
		/** 0: unknown. */
		cores: number;
		/** Available to the server (the container limit if lower); 0: unknown. */
		ram_mib: number;
		/** The container's memory limit, if one is set. */
		memory_limit_mib: number | null;
		board: string | null;
		gpus: AiGpu[];
	};
	tier: AiTier;
	reason: 'gpu' | 'low_memory' | 'few_cores' | 'arm_board' | 'mini_pc' | 'unknown';
	/** The detected tier first. */
	recommendations: AiRecommendation[];
	thresholds: AiThresholds;
}

export type AiProbeWarning =
	'small_model' | 'size_unknown' | 'slow_prompt' | 'slow_generation' | 'not_measured';

export interface AiProbeResult {
	models: { name: string; params_b: number | null }[];
	models_error: string | null;
	model: string | null;
	params_b: number | null;
	speed: {
		prompt_tokens: number;
		output_tokens: number;
		first_token_ms: number;
		total_ms: number;
		prompt_tps: number;
		generation_tps: number | null;
		/** Why the measurement stopped early, if it did. */
		cut: 'slow_generation' | 'time_cap' | null;
	} | null;
	error: string | null;
	warnings: AiProbeWarning[];
	answers: 'generate' | 'pages_only' | 'unknown';
	thresholds: AiThresholds;
	leaves_home_network: boolean;
}

export type AiJobState = 'queued' | 'running' | 'done' | 'failed' | 'cancelled';

export interface AiJobCounts {
	queued: number;
	running: number;
	done: number;
	failed: number;
	cancelled: number;
}

export interface AiJob {
	id: number;
	kind: string;
	feature: string;
	state: AiJobState;
	priority: number;
	attempts: number;
	max_attempts: number;
	error: string | null;
	created_at: number;
	finished_at: number | null;
}

export interface AiQueue {
	enabled: boolean;
	paused: boolean;
	worker_running: boolean;
	counts: AiJobCounts;
	per_feature: Record<string, AiJobCounts>;
	budget: {
		daily_requests: number;
		daily_tokens: number;
		requests_today: number;
		tokens_today: number;
		monthly_requests: number;
		monthly_tokens: number;
		requests_month: number;
		tokens_month: number;
		/** This month's hard cap is reached: no AI call runs. */
		monthly_reached: boolean;
		exhausted: boolean;
	};
	recent: AiJob[];
	/** How far the embedding for hybrid search has come. */
	embeddings: AiEmbeddingStatus;
	/** How far AI summaries, outlines and questions have come. */
	ingest: AiIngestStatus;
}

export interface AiIngestStatus {
	/** Pages with AI text. */
	pages_done: number;
	/** Pages still waiting. */
	pages_waiting: number;
	/** Pages skipped: not in a household language. */
	skipped_language: number;
	/** Pages skipped: safety boilerplate. */
	skipped_boilerplate: number;
	/** Pages whose answer was unusable. */
	skipped_failed: number;
	/** Items dropped because a code or number was not on the page. */
	dropped: number;
	/** Documents with an outline. */
	outlines: number;
	/** Re-run results waiting for review. */
	proposals: number;
	/** The household languages AI text is written in. */
	languages: string[];
	/** Figures, icons and photos described. */
	figures_done: number;
	/** Figures waiting for a description. */
	figures_waiting: number;
	/** Figures whose description was unusable. */
	figures_failed: number;
	/** Pages not looked at for figures yet. */
	figure_pages_waiting: number;
}

/** `draft`: unreviewed; `edited`: changed by a person; `hidden`: never searched. */
export type AiTextStatus = 'draft' | 'approved' | 'hidden' | 'edited';

export interface AiPageContent {
	summary: string;
	keywords: string[];
	questions: string[];
}

export interface AiOutlineSection {
	title: string;
	from: number;
	to: number;
}

/** A re-run's result, waiting for review. */
export interface AiProposal<C> {
	model: string;
	prompt_version: number;
	generated_at: number;
	dropped: number;
	content: C;
}

/** A proposal as the reviewer saw it: its row and when it was generated. */
export interface ShownProposal {
	id: number;
	generated_at: number;
}

export interface AiPageText extends AiPageContent {
	id: number;
	page_id: number;
	document_id: number;
	page_no: number;
	lang: string;
	status: AiTextStatus;
	/** `<provider id>/<model>` that wrote it. */
	model: string;
	prompt_version: number;
	generated_at: number;
	dropped: number;
	edited_by: number | null;
	edited_at: number | null;
	proposal: AiProposal<AiPageContent> | null;
}

export interface AiDocumentText {
	id: number;
	document_id: number;
	lang: string;
	outline: AiOutlineSection[];
	status: AiTextStatus;
	model: string;
	prompt_version: number;
	generated_at: number;
	dropped: number;
	edited_by: number | null;
	edited_at: number | null;
	proposal: AiProposal<{ outline: AiOutlineSection[] }> | null;
}

/** An icon or symbol and what it means, from a figure's description. */
export interface AiLegendEntry {
	symbol: string;
	meaning: string;
}

export interface AiFigureContent {
	description: string;
	labels: string[];
	legend: AiLegendEntry[];
}

/** `image`: a picture of a born-digital page; `region`: of a scanned page; `photo`: a whole photo or note. */
export type AiFigureKind = 'image' | 'region' | 'photo';

/** A figure, icon or photo found on a page, with its AI description. */
export interface AiFigure extends AiFigureContent {
	id: number;
	page_id: number;
	document_id: number;
	page_no: number;
	ord: number;
	kind: AiFigureKind;
	/** Normalized 0..1, origin top-left. */
	box: { x0: number; y0: number; x1: number; y1: number };
	/** Text read from the picture (OCR). */
	ocr_text: string;
	lang: string | null;
	status: AiTextStatus;
	/** Null until it is described. */
	model: string | null;
	prompt_version: number | null;
	generated_at: number | null;
	dropped: number;
	/** The vision model's answer was unusable (asked again on a re-run). */
	failed: boolean;
	edited_by: number | null;
	edited_at: number | null;
	proposal: AiProposal<
		AiFigureContent & { lang: string; printed?: string[]; risky?: AiFigureContent | null }
	> | null;
	/**
	 * Labels found verbatim on the page or in the picture: readers see these
	 * before the figure is approved, and nothing else of its text.
	 */
	printed: string[];
	/**
	 * Items with a negation or an instruction: the review page lists these
	 * figures first, marked "Check carefully". Null when there are none.
	 */
	risky: AiFigureContent | null;
}

export interface AiFigureInput {
	description?: string;
	labels?: string[];
	legend?: AiLegendEntry[];
	status?: Exclude<AiTextStatus, 'edited'>;
	/** The `generated_at` of the text shown: approving needs it. */
	generated_at?: number | null;
}

export interface DocumentAi {
	document_id: number;
	pages: AiPageText[];
	outlines: AiDocumentText[];
	/** Figures, icons and photos with their descriptions. */
	figures: AiFigure[];
	skipped: { page: number; reason: 'language' | 'boilerplate' | 'failed' }[];
	/** The document is one AI ingest reads (a finished manual, not a receipt). */
	eligible: boolean;
	/** AI and the ingest feature are on with a chat model. */
	available: boolean;
	current_model: string | null;
	/** A vision model is chosen too: figures are described. */
	vision: boolean;
	/** An ingest job for this document is queued or running. */
	working: boolean;
	/** A re-run is queued or running. */
	rerun_pending: boolean;
}

export interface AiPageTextInput {
	summary?: string;
	keywords?: string[];
	questions?: string[];
	status?: Exclude<AiTextStatus, 'edited'>;
}

export interface AiDocumentTextInput {
	outline?: AiOutlineSection[];
	status?: Exclude<AiTextStatus, 'edited'>;
}

export interface AiEmbeddingStatus {
	/** `<provider id>/<model>` of the chosen embedding model. */
	model: string | null;
	/** Passages (pages, or parts of long pages). */
	chunks: number;
	/** Passages embedded by the chosen model. */
	embedded: number;
	/** Pages not cut into passages yet. */
	pages_waiting: number;
}

export interface AiTotals {
	requests: number;
	tokens_in: number;
	tokens_out: number;
}

export interface AiCall {
	id: number;
	at: number;
	feature: string;
	operation: string;
	provider_id: number | null;
	provider_kind: string;
	host: string;
	model: string;
	tokens_in: number;
	tokens_out: number;
	duration_ms: number;
	outcome: 'ok' | 'error' | 'refused' | 'truncated' | 'invalid_output' | 'cancelled';
	error: string | null;
	job_id: number | null;
}

export interface AiUsage {
	today: AiTotals;
	today_jobs: AiTotals;
	recent: AiCall[];
}

// ------------------------------------------------------- cheat sheets

export type CheatSectionId = 'functions' | 'codes' | 'maintenance' | 'consumables';
export type CheatSource = 'card' | 'task' | 'part' | 'figure' | 'ai';

/** Editors only: where a line stands. */
export interface CheatReview {
	/** The text as built from its source (before any edit). */
	generated: string;
	/** Readers see this line. */
	reader_visible: boolean;
	hidden: boolean;
	/** An editor's own wording is shown. */
	edited: boolean;
	/** An editor approved the AI text as it is. */
	approved: boolean;
	/** AI text waiting for an editor before readers see it. */
	needs_approval: boolean;
	/** The source changed since the edit or approval. */
	stale: boolean;
	/** From a suggested (not yet confirmed) error-code card. */
	unconfirmed: boolean;
}

export interface CheatLine {
	key: string;
	label: string;
	text: string;
	document_id: number;
	page_no: number;
	document_title: string;
	source: CheatSource;
	/** Written by the AI (or from an AI-read figure). */
	ai: boolean;
	review?: CheatReview;
}

export interface CheatSection {
	id: CheatSectionId;
	lines: CheatLine[];
	more: number;
}

export interface CheatAiState {
	/** AI and the cheat sheet feature are on. */
	enabled: boolean;
	running: boolean;
	/** When the key functions were last written (0: never). */
	generated_at: number;
	model: string | null;
}

/** GET /api/devices/{id}/cheat-sheet. */
export interface CheatSheet {
	device_id: number;
	name: string;
	subtitle: string;
	sections: CheatSection[];
	/** The editor's view (review state on each line). */
	editor: boolean;
	/** A LAN guest's view. */
	guest: boolean;
	ai: CheatAiState | null;
	/** Editors: edits whose line is no longer on the sheet. */
	orphans?: CheatOrphan[];
}

/** An editor's change to a line that is not on the sheet any more. */
export interface CheatOrphan {
	key: string;
	kind: 'code' | 'task' | 'part' | 'figure' | 'function' | 'other';
	/** The code, symbol or function name the key holds (folded). */
	name: string;
	text: string | null;
	hidden: boolean;
	approved: boolean;
	base_text: string;
	edited_at: number;
}

/** PATCH /api/devices/{id}/cheat-sheet/lines. */
export interface CheatLineChange {
	key: string;
	/** Own wording; null: back to the generated text. */
	text?: string | null;
	hidden?: boolean;
	approved?: boolean;
	/** The generated text the editor approved (must still match). */
	seen?: string;
	/** Forget the edit (alone; also for lines no longer on the sheet). */
	discard?: boolean;
}

export interface CheatAiRequested {
	result: 'queued' | 'up_to_date' | 'no_pages' | 'off';
	ai: CheatAiState;
}

export type CheatPaper = 'a4' | 'letter';
