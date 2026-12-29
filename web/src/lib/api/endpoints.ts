import { Client } from './client';
import { ask as askStream, type AskEvent, type AskInput, type AskStatus } from '../ask';
import type {
	ShownProposal,
	Annotation,
	AnnotationList,
	DeviceAnnotation,
	NewAnnotation,
	Accepted,
	AcceptInput,
	AiDeleteAllResult,
	AiProvider,
	AiProviderInput,
	AiProviderUpdate,
	AiHardware,
	AiProbeResult,
	AiDocumentText,
	AiExtractionAccept,
	AiExtractionList,
	AiDocumentTextInput,
	AiFigure,
	AiFigureInput,
	AiPageText,
	AiPageTextInput,
	AiQueue,
	AiSettings,
	AiSettingsInput,
	AiTestResult,
	AiUsage,
	Approval,
	Assignee,
	Attachment,
	AttachmentKind,
	BackupCreated,
	Brand,
	CheatAiRequested,
	CheatLineChange,
	CheatPaper,
	CheatSheet,
	Ceremony,
	Chapter,
	CodeCard,
	CodeCardInput,
	CodeCardUpdate,
	CodeIndex,
	Consumable,
	ConsumableInput,
	Coverage,
	CoverReading,
	Device,
	DeviceDetail,
	DeviceInput,
	Document,
	DocumentAi,
	DocumentDetail,
	DocumentMetaInput,
	DocumentStatus,
	DraftFields,
	DueTask,
	Essential,
	EssentialInput,
	ExportStarted,
	ExportStatus,
	Favorite,
	FinderFound,
	FinderQuery,
	FinderSettings,
	FinderSettingsInput,
	HaDeviceCreated,
	HandoverJob,
	HandoverJobRequest,
	SlimJob,
	SlimRequest,
	HandoverSettings,
	HomeAssistantSettings,
	HomeAssistantSettingsInput,
	HomeboxConfirmedItem,
	HomeboxDraft,
	HomeboxImportResult,
	HomeboxItemPage,
	HomeboxSettings,
	HomeboxSettingsInput,
	ImportPollReport,
	ImportSource,
	ImportSourceInput,
	ImportSourceName,
	InboxPage,
	IntegrationImported,
	IntegrationStatus,
	Label,
	LabelInput,
	LanReaderSettings,
	LanReaderView,
	McpSettings,
	McpView,
	PdfFolderInput,
	PdfFolderTarget,
	PdfFolderView,
	ApiToken,
	CreatedToken,
	TokenScope,
	LedgerPage,
	LinkCreated,
	LinkCreateInput,
	LinkedIdentity,
	LinkUpdateInput,
	Location,
	LocationInput,
	LogEntry,
	LogInput,
	MatchesResponse,
	Me,
	NameplateDraft,
	NameplateFiled,
	NameplateList,
	NameplatesUploaded,
	Note,
	NotifyChannel,
	NotifyChannelInput,
	NotifyChannelPatch,
	NotifyDelivery,
	NotifyTestResult,
	OutboundSettings,
	PageData,
	PaperlessPage,
	PaperlessSettings,
	PaperlessSettingsInput,
	PasskeyInfo,
	Pin,
	Preset,
	PublicUrl,
	Recent,
	RecoveryNotice,
	DeviceRecalls,
	RecallList,
	RecallMatch,
	RecallSettings,
	RecallStatus,
	RevisionImported,
	SearchResponse,
	SessionResponse,
	SetupStatus,
	SharedFiles,
	ShoppingGroup,
	ShoppingState,
	SignInInput,
	SignInMethods,
	SignInTest,
	SignInView,
	SourceCheck,
	SourceWatchList,
	SourceWatchSettings,
	StickerLayout,
	SynonymGroup,
	Task,
	TaskInput,
	TaskSuggestions,
	TocEntry,
	UploadResult,
	UrlImported,
	UrlImportInput,
	User,
	UserChannel,
	UserCreate,
	UserPatch,
	Membership,
	Space,
	SpaceView,
	WarrantyEnding,
	ShareLink,
	ShareLinkCreated,
	ShareLinkInput,
	ShareLinkList,
	ShareLinkSettings,
	ShareLinkViews,
	ShareTarget
} from './types';

/** Typed wrappers around the endpoints the UI uses. */
export function endpoints(c: Client) {
	return {
		/** The client (URLs for offline copies). */
		client: c,
		setupStatus: () => c.get<SetupStatus>('/setup'),
		setup: (body: {
			username: string;
			password: string;
			display_name?: string;
			languages: string[];
		}) => c.post<SessionResponse>('/setup', body),
		login: (username: string, password: string) =>
			c.post<SessionResponse>('/auth/login', { username, password }),
		logout: () => c.post<void>('/auth/logout'),
		me: () => c.get<Me>('/me'),
		signInMethods: () => c.get<SignInMethods>('/auth/methods'),
		/** Where the browser goes to sign in with the OIDC provider. */
		oidcStartUrl: (next: string) => c.url('/auth/oidc/start', { next }),
		/** Starts linking the signed-in account; returns the provider URL to go to. */
		oidcLink: () => c.post<{ url: string }>('/auth/oidc/link', {}),
		passkeyLoginOptions: (username?: string) =>
			c.post<Ceremony>('/auth/passkey/options', username ? { username } : {}),
		passkeyLogin: (ceremony: string, credential: unknown) =>
			c.post<SessionResponse>('/auth/passkey', { ceremony, credential }),
		myPasskeys: () => c.get<PasskeyInfo[]>('/me/passkeys'),
		passkeyRegisterOptions: (name: string, readerDevice: boolean) =>
			c.post<Ceremony>('/me/passkeys/options', { name, reader_device: readerDevice }),
		registerPasskey: (ceremony: string, credential: unknown) =>
			c.post<PasskeyInfo>('/me/passkeys', { ceremony, credential }),
		renamePasskey: (id: number, name: string) =>
			c.patch<PasskeyInfo>(`/me/passkeys/${id}`, { name }),
		deletePasskey: (id: number) => c.delete<void>(`/me/passkeys/${id}`),
		myIdentities: () => c.get<LinkedIdentity[]>('/me/identities'),
		unlinkIdentity: (id: number) => c.delete<void>(`/me/identities/${id}`),
		signInSettings: () => c.get<SignInView>('/settings/sign-in'),
		signInRecovery: () => c.get<RecoveryNotice[]>('/settings/sign-in/recovery'),
		setSignInSettings: (s: SignInInput) => c.put<SignInView>('/settings/sign-in', s),
		testSignIn: (issuer?: string) =>
			c.post<SignInTest>('/settings/sign-in/test', issuer ? { issuer } : {}),
		lanReader: () => c.get<LanReaderView>('/settings/lan-reader'),
		setLanReader: (s: LanReaderSettings) => c.put<LanReaderView>('/settings/lan-reader', s),
		shareLinkSettings: () => c.get<ShareLinkSettings>('/settings/share-links'),
		setShareLinkSettings: (s: ShareLinkSettings) =>
			c.put<ShareLinkSettings>('/settings/share-links', s),
		dismissShareLinkRestore: () => c.delete<void>('/settings/share-links/last-restore'),
		shareLinks: (target: ShareTarget) => c.get<ShareLinkList>('/share-links', target),
		createShareLink: (input: ShareLinkInput) => c.post<ShareLinkCreated>('/share-links', input),
		revokeShareLink: (id: number) => c.post<ShareLink>(`/share-links/${id}/revoke`),
		shareLinkViews: (id: number) => c.get<ShareLinkViews>(`/share-links/${id}/views`),
		pdfFolder: () => c.get<PdfFolderView>('/settings/pdf-folder'),
		setPdfFolder: (s: PdfFolderInput) => c.put<PdfFolderView>('/settings/pdf-folder', s),
		syncPdfFolder: (target: PdfFolderTarget, confirm = false) =>
			c.post<PdfFolderView>('/pdf-folder/sync', { target, confirm }),
		mcpSettings: () => c.get<McpView>('/settings/mcp'),
		setMcpSettings: (s: McpSettings) => c.put<McpView>('/settings/mcp', s),
		tokens: () => c.get<ApiToken[]>('/tokens'),
		createToken: (name: string, scope: TokenScope = 'api') =>
			c.post<CreatedToken>('/tokens', { name, scope }),
		revokeToken: (id: number) => c.delete<void>(`/tokens/${id}`),
		search: (
			q: string,
			opts: { device?: number; document?: number; limit?: number; allLanguages?: boolean } = {},
			signal?: AbortSignal
		) =>
			c.get<SearchResponse>(
				'/search',
				{
					q,
					device: opts.device,
					document: opts.document,
					limit: opts.limit,
					all_languages: opts.allLanguages ? true : undefined
				},
				signal
			),
		setPreferences: (prefs: { language_only: string | null }) =>
			c.put<User>('/me/preferences', prefs),
		synonyms: () => c.get<SynonymGroup[]>('/synonyms'),
		createSynonyms: (terms: string[]) => c.post<SynonymGroup>('/synonyms', { terms }),
		updateSynonyms: (id: number, terms: string[]) =>
			c.put<SynonymGroup>(`/synonyms/${id}`, { terms }),
		deleteSynonyms: (id: number) => c.delete<void>(`/synonyms/${id}`),
		locations: () => c.get<Location[]>('/locations'),
		brands: () => c.get<Brand[]>('/brands'),
		devices: () => c.get<Device[]>('/devices'),
		device: (id: number) => c.get<DeviceDetail>(`/devices/${id}`),
		documents: () => c.get<Document[]>('/documents'),
		document: (id: number) => c.get<DocumentDetail>(`/documents/${id}`),
		documentFileUrl: (id: number) => c.url(`/documents/${id}/file`),
		/** The document as a PDF (derived for images), for the viewer. */
		documentPdfUrl: (id: number) => c.url(`/documents/${id}/pdf`),
		thumbUrl: (id: number, page: number) => c.url(`/documents/${id}/pages/${page}/thumb`),
		toc: (id: number) => c.get<TocEntry[]>(`/documents/${id}/toc`),
		chapters: (id: number) => c.get<Chapter[]>(`/documents/${id}/chapters`),
		updateDocument: (id: number, meta: DocumentMetaInput) =>
			c.put<Document>(`/documents/${id}`, meta),
		devicePhotoUrl: (id: number, version?: string | null) =>
			c.url(`/devices/${id}/photo`, version ? { v: version.slice(0, 12) } : undefined),
		setDevicePhoto: (id: number, file: Blob) => {
			const form = new FormData();
			form.append('file', file);
			return c.put<Device>(`/devices/${id}/photo`, form);
		},
		removeDevicePhoto: (id: number) => c.delete<void>(`/devices/${id}/photo`),
		// ------------------------------------- warranty, log, consumables
		attachments: (deviceId: number) => c.get<Attachment[]>(`/devices/${deviceId}/attachments`),
		addAttachment: (deviceId: number, kind: AttachmentKind, file: File) => {
			const form = new FormData();
			form.append('kind', kind);
			form.append('file', file);
			return c.post<Attachment>(`/devices/${deviceId}/attachments`, form);
		},
		/** The stored receipt or warranty card (a plain link: GET). */
		attachmentUrl: (id: number) => c.url(`/attachments/${id}`),
		deleteAttachment: (id: number) => c.delete<void>(`/attachments/${id}`),
		deviceLog: (deviceId: number) => c.get<LogEntry[]>(`/devices/${deviceId}/log`),
		createLog: (deviceId: number, input: LogInput) =>
			c.post<LogEntry>(`/devices/${deviceId}/log`, input),
		updateLog: (id: number, input: LogInput) => c.put<LogEntry>(`/log/${id}`, input),
		deleteLog: (id: number) => c.delete<void>(`/log/${id}`),
		/** The warranty claim pack ZIP (a plain link: GET). */
		claimPackUrl: (deviceId: number, redactPrices = false) =>
			c.url(`/devices/${deviceId}/claim-pack`, {
				redact_prices: redactPrices ? true : undefined
			}),
		warrantiesEnding: (withinDays = 60) =>
			c.get<WarrantyEnding[]>('/warranties', { within_days: withinDays }),
		consumables: (deviceId: number) => c.get<Consumable[]>(`/devices/${deviceId}/consumables`),
		createConsumable: (deviceId: number, input: ConsumableInput) =>
			c.post<Consumable>(`/devices/${deviceId}/consumables`, input),
		updateConsumable: (id: number, input: ConsumableInput) =>
			c.put<Consumable>(`/consumables/${id}`, input),
		deleteConsumable: (id: number) => c.delete<void>(`/consumables/${id}`),
		setShopping: (id: number, state: ShoppingState | null) =>
			c.put<Consumable>(`/consumables/${id}/shopping`, { state }),
		shoppingList: () => c.get<{ groups: ShoppingGroup[] }>('/shopping-list'),
		clearShopping: () => c.post<{ cleared: number }>('/shopping-list/clear'),
		// ------------------------------------------------- maintenance
		tasks: (deviceId: number) => c.get<Task[]>(`/devices/${deviceId}/tasks`),
		createTask: (deviceId: number, input: TaskInput) =>
			c.post<Task>(`/devices/${deviceId}/tasks`, input),
		updateTask: (id: number, input: TaskInput) => c.put<Task>(`/tasks/${id}`, input),
		deleteTask: (id: number) => c.delete<void>(`/tasks/${id}`),
		taskDone: (id: number, input: { date?: string; note?: string | null } = {}) =>
			c.post<{ task: Task; log: LogEntry }>(`/tasks/${id}/done`, input),
		dueTasks: (withinDays = 14) =>
			c.get<DueTask[]>('/maintenance/due', { within_days: withinDays }),
		taskSuggestions: (deviceId: number) =>
			c.get<TaskSuggestions>(`/devices/${deviceId}/task-suggestions`),
		approveSuggestion: (deviceId: number, input: Approval) =>
			c.post<{ task: Task | null; consumable: Consumable | null }>(
				`/devices/${deviceId}/task-suggestions/approve`,
				input
			),
		dismissSuggestion: (deviceId: number, key: string) =>
			c.post<void>(`/devices/${deviceId}/task-suggestions/dismiss`, { key }),
		aiExtractions: (deviceId: number) =>
			c.get<AiExtractionList>(`/devices/${deviceId}/ai/extractions`),
		acceptAiExtraction: (id: number, input: AiExtractionAccept) =>
			c.post<{ kind: 'code' | 'task' | 'part'; id: number }>(`/ai/extractions/${id}/accept`, input),
		dismissAiExtraction: (id: number, generatedAt: number) =>
			c.post<void>(`/ai/extractions/${id}/dismiss`, { generated_at: generatedAt }),
		presets: () => c.get<Preset[]>('/presets'),
		/** People who can be given a task of `deviceId` (they see its space). */
		assignees: (deviceId: number) => c.get<Assignee[]>('/assignees', { device: deviceId }),
		page: (id: number, page: number, signal?: AbortSignal) =>
			c.get<PageData>(`/documents/${id}/pages/${page}`, undefined, signal),
		matches: (id: number, page: number, q: string, signal?: AbortSignal) =>
			c.get<MatchesResponse>(`/documents/${id}/pages/${page}/matches`, { q }, signal),
		documentPins: (id: number) => c.get<Pin[]>(`/documents/${id}/pins`),
		devicePins: (id: number) => c.get<Pin[]>(`/devices/${id}/pins`),
		createPin: (deviceId: number, pin: { document_id: number; page_no: number; title: string }) =>
			c.post<Pin>(`/devices/${deviceId}/pins`, pin),
		updatePin: (id: number, change: { title?: string; page_no?: number }) =>
			c.patch<Pin>(`/pins/${id}`, change),
		deletePin: (id: number) => c.delete<void>(`/pins/${id}`),
		reorderPins: (deviceId: number, ids: number[]) =>
			c.put<Pin[]>(`/devices/${deviceId}/pins/order`, { ids }),
		deviceCodes: (id: number) => c.get<CodeCard[]>(`/devices/${id}/codes`),
		createCode: (deviceId: number, input: CodeCardInput) =>
			c.post<CodeCard>(`/devices/${deviceId}/codes`, input),
		updateCode: (id: number, change: CodeCardUpdate) =>
			c.patch<CodeCard>(`/code-cards/${id}`, change),
		deleteCode: (id: number) => c.delete<void>(`/code-cards/${id}`),
		// ------------------------------------------------ cheat sheets
		cheatSheet: (id: number, readerView = false) =>
			c.get<CheatSheet>(`/devices/${id}/cheat-sheet`, readerView ? { view: 'reader' } : undefined),
		updateCheatLine: (id: number, change: CheatLineChange) =>
			c.patch<CheatSheet>(`/devices/${id}/cheat-sheet/lines`, change),
		requestCheatAi: (id: number) => c.post<CheatAiRequested>(`/devices/${id}/cheat-sheet/ai`),
		/** The printable PDF (a plain link: GET). */
		cheatSheetPdfUrl: (id: number, paper: CheatPaper) =>
			c.url(`/devices/${id}/cheat-sheet.pdf`, { paper }),
		codeIndex: (code: string, signal?: AbortSignal) =>
			c.get<CodeIndex>(`/codes/${encodeURIComponent(code)}`, undefined, signal),
		notes: (id: number, page?: number) => c.get<Note[]>(`/documents/${id}/notes`, { page }),
		createNote: (id: number, page_no: number, body: string) =>
			c.post<Note>(`/documents/${id}/notes`, { page_no, body }),
		deviceNotes: (id: number) => c.get<Note[]>(`/devices/${id}/notes`),
		createDeviceNote: (id: number, body: string) => c.post<Note>(`/devices/${id}/notes`, { body }),
		updateNote: (id: number, body: string) => c.put<Note>(`/notes/${id}`, { body }),
		deleteNote: (id: number) => c.delete<void>(`/notes/${id}`),
		// ------------------------------------------------ annotations
		annotations: (id: number, page?: number, signal?: AbortSignal) =>
			c.get<AnnotationList>(`/documents/${id}/annotations`, { page }, signal),
		createAnnotation: (id: number, input: NewAnnotation) =>
			c.post<Annotation>(`/documents/${id}/annotations`, input),
		updateAnnotation: (id: number, change: { body?: string; private?: boolean }) =>
			c.patch<Annotation>(`/annotations/${id}`, change),
		deleteAnnotation: (id: number) => c.delete<void>(`/annotations/${id}`),
		deviceAnnotations: (id: number) => c.get<DeviceAnnotation[]>(`/devices/${id}/annotations`),
		essentials: () => c.get<Essential[]>('/house-essentials'),
		favorites: () => c.get<Favorite[]>('/favorites'),
		addFavorite: (target: { device_id?: number; document_id?: number }) =>
			c.post<Favorite>('/favorites', target),
		removeFavorite: (id: number) => c.delete<void>(`/favorites/${id}`),
		recents: (limit = 8) => c.get<Recent[]>('/recents', { limit }),
		recordRecent: (target: { device_id?: number; document_id?: number; page_no?: number }) =>
			c.post<Recent>('/recents', target),

		// ------------------------------------------------ import & management
		/** Where `uploadFile` posts files (multipart). */
		uploadUrl: () => c.url('/documents'),
		documentStatus: (id: number, signal?: AbortSignal) =>
			c.get<DocumentStatus>(`/documents/${id}/status`, undefined, signal),
		deleteDocument: (id: number) => c.delete<void>(`/documents/${id}`),
		reprocess: (id: number) => c.post<DocumentStatus>(`/documents/${id}/reprocess`),
		inbox: (opts: { limit?: number; before?: number | null } = {}) =>
			c.get<InboxPage>('/inbox', { limit: opts.limit, before: opts.before }),
		acceptInbox: (id: number, input: AcceptInput = {}) =>
			c.post<Accepted>(`/inbox/${id}/accept`, input),
		importUrl: (input: UrlImportInput) => c.post<UrlImported>('/import/url', input),
		// ------------------------------------------- links and shares
		createLink: (input: LinkCreateInput) => c.post<LinkCreated>('/links', input),
		updateLink: (id: number, input: LinkUpdateInput) =>
			c.put<Document>(`/documents/${id}/link`, input),
		takeSnapshot: (id: number) => c.post<Document>(`/documents/${id}/snapshot`),
		deleteSnapshot: (id: number) => c.delete<void>(`/documents/${id}/snapshot`),
		snapshotUrl: (id: number) => c.url(`/documents/${id}/snapshot`),
		shared: (id: string) => c.get<SharedFiles>(`/share/${encodeURIComponent(id)}`),
		importShared: (id: string) => c.post<UploadResult>(`/share/${encodeURIComponent(id)}/import`),
		discardShared: (id: string) => c.delete<void>(`/share/${encodeURIComponent(id)}`),
		createDevice: (input: DeviceInput) => c.post<DeviceDetail>('/devices', input),
		updateDevice: (id: number, input: DeviceInput) => c.put<DeviceDetail>(`/devices/${id}`, input),
		deleteDevice: (id: number) => c.delete<void>(`/devices/${id}`),
		linkDocument: (deviceId: number, docId: number) =>
			c.put<void>(`/devices/${deviceId}/documents/${docId}`),
		unlinkDocument: (deviceId: number, docId: number) =>
			c.delete<void>(`/devices/${deviceId}/documents/${docId}`),
		createLocation: (input: LocationInput) => c.post<Location>('/locations', input),
		updateLocation: (id: number, input: LocationInput) =>
			c.put<Location>(`/locations/${id}`, input),
		deleteLocation: (id: number) => c.delete<void>(`/locations/${id}`),
		createEssential: (input: EssentialInput) => c.post<Essential>('/house-essentials', input),
		updateEssential: (id: number, input: EssentialInput) =>
			c.put<Essential>(`/house-essentials/${id}`, input),
		deleteEssential: (id: number) => c.delete<void>(`/house-essentials/${id}`),
		spaces: () => c.get<SpaceView[]>('/spaces'),
		createSpace: (name: string) => c.post<Space>('/spaces', { name }),
		renameSpace: (id: number, name: string) => c.patch<Space>(`/spaces/${id}`, { name }),
		deleteSpace: (id: number) => c.delete<void>(`/spaces/${id}`),
		reorderSpaces: (ids: number[]) => c.put<Space[]>('/spaces/order', { ids }),
		userSpaces: (id: number) => c.get<{ spaces: Membership[] }>(`/users/${id}/spaces`),
		setUserSpaces: (id: number, spaces: Membership[]) =>
			c.put<{ spaces: Membership[] }>(`/users/${id}/spaces`, { spaces }),
		moveDevice: (id: number, spaceId: number, locationId?: number | null) =>
			c.post<{ documents: number[] }>(`/devices/${id}/space`, {
				space_id: spaceId,
				...(locationId ? { location_id: locationId } : {})
			}),
		users: () => c.get<User[]>('/users'),
		createUser: (input: UserCreate) => c.post<User>('/users', input),
		updateUser: (id: number, patch: UserPatch) => c.patch<User>(`/users/${id}`, patch),
		deleteUser: (id: number) => c.delete<void>(`/users/${id}`),
		changePassword: (current_password: string, new_password: string) =>
			c.put<void>('/me/password', { current_password, new_password }),
		languages: () => c.get<{ languages: string[] }>('/settings/languages'),
		setLanguages: (languages: string[]) =>
			c.put<{ languages: string[] }>('/settings/languages', { languages }),
		outboundSettings: () => c.get<OutboundSettings>('/settings/outbound'),
		setOutboundSettings: (change: Partial<OutboundSettings>) =>
			c.put<OutboundSettings>('/settings/outbound', change),
		// ------------------------------------------------------------ stickers
		labels: (deviceId?: number) => c.get<Label[]>('/labels', { device: deviceId }),
		label: (code: string) => c.get<Label>(`/labels/${encodeURIComponent(code)}`),
		createLabel: (input: LabelInput) => c.post<Label>('/labels', input),
		updateLabel: (code: string, input: LabelInput) =>
			c.put<Label>(`/labels/${encodeURIComponent(code)}`, input),
		deleteLabel: (code: string) => c.delete<void>(`/labels/${encodeURIComponent(code)}`),
		/** The printable sticker PDF (a plain link: GET, no CSRF needed). */
		stickerPdfUrl: (opts: {
			ids: string[];
			layout: StickerLayout;
			start?: number;
			baseUrl?: string;
		}) =>
			c.url('/labels/sheet.pdf', {
				ids: opts.ids.join(','),
				layout: opts.layout,
				start: opts.start,
				base_url: opts.baseUrl
			}),
		publicUrl: () => c.get<PublicUrl>('/settings/public-url'),
		setPublicUrl: (url: string | null) =>
			c.put<PublicUrl>('/settings/public-url', { public_base_url: url }),
		// -------------------------------------------------- backup and export
		exportStatus: () => c.get<ExportStatus>('/export'),
		startExport: (options?: { include_private_annotations?: boolean }) =>
			c.post<ExportStarted>('/export', options),
		createBackup: () => c.post<BackupCreated>('/backup'),
		/** The backup ZIP (a plain link: GET, the browser streams it to disk). */
		backupUrl: (id: string) => c.url(`/backup/${encodeURIComponent(id)}`),
		// ------------------------------------------------------ notifications
		notifyChannels: () => c.get<NotifyChannel[]>('/notify/channels'),
		createNotifyChannel: (input: NotifyChannelInput) =>
			c.post<NotifyChannel>('/notify/channels', input),
		updateNotifyChannel: (id: number, patch: NotifyChannelPatch) =>
			c.patch<NotifyChannel>(`/notify/channels/${id}`, patch),
		deleteNotifyChannel: (id: number) => c.delete<void>(`/notify/channels/${id}`),
		testNotifyChannel: (id: number, to?: string) =>
			c.post<NotifyTestResult>(`/notify/channels/${id}/test`, to ? { to } : {}),
		notifyDeliveries: (limit = 20) => c.get<NotifyDelivery[]>('/notify/deliveries', { limit }),
		myNotifyChannels: () => c.get<UserChannel[]>('/notify/me'),
		optIn: (channelId: number, address: string | null) =>
			c.put<UserChannel>(`/notify/me/${channelId}`, address ? { address } : {}),
		optOut: (channelId: number) => c.delete<void>(`/notify/me/${channelId}`),
		// ------------------------------------------------- nameplates
		nameplates: () => c.get<NameplateList>('/nameplates'),
		uploadNameplates: (files: File[]) => {
			const form = new FormData();
			for (const f of files) form.append('file', f, f.name);
			return c.post<NameplatesUploaded>('/nameplates', form);
		},
		nameplatePhotoUrl: (id: number) => c.url(`/nameplates/${id}/photo`),
		updateNameplate: (id: number, fields: DraftFields) =>
			c.put<NameplateDraft>(`/nameplates/${id}`, fields),
		acceptNameplate: (
			id: number,
			input: { fields?: DraftFields; location_id?: number | null } = {}
		) => c.post<NameplateFiled>(`/nameplates/${id}/accept`, input),
		mergeNameplate: (id: number, deviceId: number) =>
			c.post<NameplateFiled>(`/nameplates/${id}/merge`, { device_id: deviceId }),
		retryNameplate: (id: number) => c.post<NameplateDraft>(`/nameplates/${id}/retry`),
		discardNameplate: (id: number) => c.delete<void>(`/nameplates/${id}`),
		// --------------------------------------------- manual finder
		finderSearch: (q: FinderQuery, signal?: AbortSignal) =>
			c.request<FinderFound>('/finder/search', { method: 'POST', body: q, signal }),
		finderCover: (photo: File, signal?: AbortSignal) => {
			const form = new FormData();
			form.append('photo', photo, photo.name || 'cover.jpg');
			return c.request<CoverReading>('/finder/cover', { method: 'POST', body: form, signal });
		},
		finderSettings: () => c.get<FinderSettings>('/settings/finder'),
		setFinderSettings: (input: FinderSettingsInput) =>
			c.put<FinderSettings>('/settings/finder', input),
		// ---------------------------------------------- source watch
		sourceWatch: () => c.get<SourceWatchList>('/source-watch'),
		sourceWatchSettings: () => c.get<SourceWatchSettings>('/settings/source-watch'),
		setSourceWatchSettings: (input: SourceWatchSettings) =>
			c.put<SourceWatchSettings>('/settings/source-watch', input),
		checkSource: (documentId: number) =>
			c.post<SourceCheck>(`/documents/${documentId}/source/check`),
		dismissSource: (documentId: number) =>
			c.post<SourceCheck>(`/documents/${documentId}/source/dismiss`),
		importRevision: (documentId: number) =>
			c.post<RevisionImported>(`/documents/${documentId}/source/import`),
		// ----------------------------------------------- recall alerts
		deviceRecalls: (deviceId: number) => c.get<DeviceRecalls>(`/devices/${deviceId}/recalls`),
		recalls: (status: 'suggested' | 'confirmed' | 'dismissed' = 'suggested') =>
			c.get<RecallList>(`/recalls?status=${status}`),
		confirmRecall: (matchId: number) => c.post<RecallMatch>(`/recall-matches/${matchId}/confirm`),
		dismissRecall: (matchId: number) => c.post<RecallMatch>(`/recall-matches/${matchId}/dismiss`),
		restoreRecall: (matchId: number) => c.post<RecallMatch>(`/recall-matches/${matchId}/restore`),
		recallStatus: () => c.get<RecallStatus>('/settings/recalls'),
		setRecallSettings: (input: RecallSettings) => c.put<RecallStatus>('/settings/recalls', input),
		checkRecalls: () => c.post<{ started: boolean }>('/recalls/check'),
		// ----------------------------------------------------- import sources
		importSources: () => c.get<ImportSource[]>('/import/sources'),
		updateImportSource: (source: ImportSourceName, input: ImportSourceInput) =>
			c.put<ImportSource>(`/import/sources/${source}`, input),
		pollImportSource: (source: ImportSourceName) =>
			c.post<ImportPollReport>(`/import/sources/${source}/poll`),
		// ------------------------------------------- print & handover
		handoverSettings: () => c.get<HandoverSettings>('/handover/settings'),
		setHandoverSettings: (input: HandoverSettings) =>
			c.put<HandoverSettings>('/handover/settings', input),
		startHandoverJob: (input: HandoverJobRequest) => c.post<HandoverJob>('/handover/jobs', input),
		handoverJob: (id: string, signal?: AbortSignal) =>
			c.request<HandoverJob>(`/handover/jobs/${encodeURIComponent(id)}`, { signal }),
		/** The finished file (a plain link: GET, the browser saves it). */
		handoverFileUrl: (id: string) => c.url(`/handover/jobs/${encodeURIComponent(id)}/file`),
		// ------------------------------------------------- slim edition
		startSlim: (device: number, input: SlimRequest) =>
			c.post<SlimJob>(`/devices/${device}/slim`, input),
		slimJob: (id: string, signal?: AbortSignal) =>
			c.request<SlimJob>(`/slim/${encodeURIComponent(id)}`, { signal }),
		/** The finished PDF (a plain link: GET, the browser saves it). */
		slimFileUrl: (id: string) => c.url(`/slim/${encodeURIComponent(id)}/file`),
		// ------------------------------------ Paperless-ngx and Homebox
		integrations: () => c.get<IntegrationStatus>('/integrations'),
		paperlessSettings: () => c.get<PaperlessSettings>('/settings/paperless'),
		setPaperlessSettings: (input: PaperlessSettingsInput) =>
			c.put<PaperlessSettings>('/settings/paperless', input),
		homeboxSettings: () => c.get<HomeboxSettings>('/settings/homebox'),
		setHomeboxSettings: (input: HomeboxSettingsInput) =>
			c.put<HomeboxSettings>('/settings/homebox', input),
		paperlessSearch: (query: string, page = 1, signal?: AbortSignal) =>
			c.get<PaperlessPage>('/paperless/documents', { query, page }, signal),
		paperlessImport: (pid: number, deviceId?: number) =>
			c.post<IntegrationImported>(`/paperless/documents/${pid}/import`, {
				device_id: deviceId
			}),
		paperlessLink: (pid: number, deviceId?: number) =>
			c.post<IntegrationImported>(`/paperless/documents/${pid}/link`, { device_id: deviceId }),
		/** Turns a Paperless link into a stored copy. */
		paperlessKeepCopy: (documentId: number) =>
			c.post<Document>(`/documents/${documentId}/paperless/import`),
		paperlessFileUrl: (documentId: number) => c.url(`/documents/${documentId}/paperless/file`),
		homeboxItems: (q: string, page = 1, signal?: AbortSignal) =>
			c.get<HomeboxItemPage>('/homebox/items', { q, page }, signal),
		homeboxPreview: (itemIds: string[]) =>
			c.post<{ drafts: HomeboxDraft[] }>('/homebox/preview', { item_ids: itemIds }),
		homeboxImport: (items: HomeboxConfirmedItem[]) =>
			c.post<HomeboxImportResult>('/homebox/import', { items }),
		// ------------------------------------------- Home Assistant
		homeAssistantSettings: () => c.get<HomeAssistantSettings>('/settings/home-assistant'),
		setHomeAssistantSettings: (input: HomeAssistantSettingsInput) =>
			c.put<HomeAssistantSettings>('/settings/home-assistant', input),
		newInstanceId: () => c.post<HomeAssistantSettings>('/settings/home-assistant/instance-id'),
		haCoverage: () => c.get<Coverage>('/home-assistant/coverage'),
		haCreateDevice: (haId: string, name?: string) =>
			c.post<HaDeviceCreated>(`/home-assistant/devices/${encodeURIComponent(haId)}/create`, {
				name
			}),
		haLinkDevice: (haId: string, deviceId: number) =>
			c.post<Device>(`/home-assistant/devices/${encodeURIComponent(haId)}/link`, {
				device_id: deviceId
			}),
		haUnlinkDevice: (deviceId: number) => c.delete<Device>(`/devices/${deviceId}/home-assistant`),
		// ------------------------------------------------------- AI
		aiSettings: () => c.get<AiSettings>('/settings/ai'),
		setAiSettings: (input: AiSettingsInput) => c.put<AiSettings>('/settings/ai', input),
		createAiProvider: (input: AiProviderInput) => c.post<AiProvider>('/ai/providers', input),
		updateAiProvider: (id: number, input: AiProviderUpdate) =>
			c.put<AiProvider>(`/ai/providers/${id}`, input),
		deleteAiProvider: (id: number) => c.delete<void>(`/ai/providers/${id}`),
		testAiProvider: (id: number, model?: string) =>
			c.post<AiTestResult>(`/ai/providers/${id}/test`, { model: model || undefined }),
		aiHardware: () => c.get<AiHardware>('/ai/hardware'),
		probeAiProvider: (id: number, input: { model?: string; measure?: boolean }) =>
			c.post<AiProbeResult>(`/ai/providers/${id}/probe`, input),
		aiQueue: () => c.get<AiQueue>('/ai/queue'),
		pauseAiQueue: () => c.post<AiQueue>('/ai/queue/pause'),
		resumeAiQueue: () => c.post<AiQueue>('/ai/queue/resume'),
		aiTestJob: (feature?: string) => c.post<{ id: number }>('/ai/queue/test', { feature }),
		aiUsage: () => c.get<AiUsage>('/ai/usage'),
		aiDeleteAll: (confirm: string) => c.post<AiDeleteAllResult>('/ai/delete-all', { confirm }),
		// ------------------------------------------- AI page text
		documentAi: (id: number) => c.get<DocumentAi>(`/documents/${id}/ai`),
		updateAiPageText: (id: number, input: AiPageTextInput) =>
			c.patch<AiPageText>(`/ai/page-texts/${id}`, input),
		updateAiDocumentText: (id: number, input: AiDocumentTextInput) =>
			c.patch<AiDocumentText>(`/ai/document-texts/${id}`, input),
		updateAiFigure: (id: number, input: AiFigureInput) =>
			c.patch<AiFigure>(`/ai/figures/${id}`, input),
		/** "Approve all for this manual": exactly these figures, as shown. */
		approveAiFigures: (id: number, figures: ShownProposal[]) =>
			c.post<{ approved: number }>(`/documents/${id}/ai/figures/approve`, { figures }),
		rerunDocumentAi: (id: number) => c.post<{ job_id: number }>(`/documents/${id}/ai/rerun`),
		resolveAiProposals: (
			id: number,
			input: {
				action: 'accept' | 'discard';
				page_texts: ShownProposal[];
				document_texts: ShownProposal[];
				figures?: ShownProposal[];
			}
		) => c.post<{ changed: number }>(`/documents/${id}/ai/proposals`, input),
		askStatus: () => c.get<AskStatus>('/ask'),
		/** Asks; `onEvent` gets the pages, each checked sentence and the verdict. */
		ask: (input: AskInput, onEvent: (e: AskEvent) => void, signal?: AbortSignal) =>
			askStream(c.base, input, onEvent, signal),
		rateAnswer: (id: number, helpful: boolean) => c.post<void>(`/ask/${id}/rating`, { helpful }),
		ledger: (opts: { limit?: number; before?: number | null; feature?: string } = {}) =>
			c.get<LedgerPage>('/outbound', {
				limit: opts.limit,
				before: opts.before,
				feature: opts.feature
			})
	};
}

export type Api = ReturnType<typeof endpoints>;
