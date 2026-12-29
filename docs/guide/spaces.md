[← Documentation index](../README.md)

# Spaces

One installation can hold several separate households ("spaces"): your home, a
holiday flat, a workshop. Everything lives in exactly one space: locations, devices,
documents, stickers, house essentials and nameplate photos. A fresh install, or one
updated from an earlier version, has one space ("Home") with everyone in it, and
looks exactly as before: no switcher, nothing new to choose.

- **Managing spaces (admins):** *Manage → Spaces* adds, renames, sorts and deletes
  spaces. Only an empty space can be deleted (the message says what is still in it),
  and never the last one.
- **Who sees what:** *Manage → People and roles → Spaces* sets, per person and space,
  "Not a member", "Member" or "Member, read only". A space someone is not a member of is
  invisible to them everywhere: lists, search, error codes, Ask and AI, reminders and
  notifications, the house binder, MCP and the Home Assistant integration. Opening
  something of another space by its address answers "not found". A member works in
  the space with their own role, and follows it when it changes (a reader made an
  editor can edit there at once); "read only" keeps someone to reading in that space
  whatever their role. Admins see and edit every space.
- **New people** join the first space (*Manage → Spaces* order) as members; when
  there are several spaces, the "New person" form lets you choose.
- **The switcher** ("Show space", in the sidebar or the phone menu) shows only for
  people with more than one space. "All my spaces" lists everything they can see;
  choosing one space narrows lists and search to it, and new devices, locations and
  uploads go there. New devices can also be placed with the "Space" field.
- **Moving a device:** *Manage → Devices → (device) → Move to another space* (an
  editor of both spaces). Its documents, stickers and search entries move with it;
  a document that another device in the old space also uses has to be unlinked there
  first.
- **Imports without a person** (the watch folder, e-mail import) land in the first
  space. The home-network reader (no sign-in) sees the first space only. An `mcp`,
  `mcp-write`, `webdav` or `home-assistant` token sees its owner's spaces; the Home Assistant app's own Assist
  token belongs to an admin and sees every space.
- **Admin-wide:** backups, the open-anywhere export, the folder mirror and the copies
  of the [PDF folder](pdf-folder.md) on a share or WebDAV server always hold
  every space; notification channels an admin sets up for the household (webhooks,
  Home Assistant) carry every space's events, while personal channels (e-mail, ntfy,
  Gotify, Apprise) only reach people who can see the space the message is about.
