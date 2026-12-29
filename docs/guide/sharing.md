[← Documentation index](../README.md)

# Share links

A share link lets someone outside the household (a guest, a house sitter, a
neighbour) read what they need about one device, one location or a whole space (the
"house manual") without an account. Share links are **off by default**; an admin
turns them on in *Manage → Settings → Share links*. Switched off, every `/s/...`
address answers "not found" and the create form is hidden (existing links can still
be revoked).

- **Making one:** admins and the space's editors use the *Share links* card on a
  device page, *Manage → Locations → Share*, or *Manage → House essentials* (house
  manual). Say who it is for, how long it works (1 day to 90 days), and whether the
  manual files are included (as page images) and, only then, may also be downloaded
  as a PDF. Both are off unless you tick them.
- **The link is shown once.** Only a hash of it is stored; copy it when it appears.
  The address in front of `/s/...` is the public address an admin saved (*Manage →
  Settings → Address on stickers*). Without one, the app uses the address you opened it
  with and says so; the server never takes it from the request's `Host` or
  `X-Forwarded-Host` unless the request came through a trusted proxy
  (`MANUALHIVE_TRUSTED_PROXIES`). Set the public address so links work outside your
  network.
- **What the guest sees:** your notes, the house essentials and the official links
  (each saying whether it leads to the manufacturer's site or was saved by the
  household), plus manual pages if included. A device link shows only the house
  essentials that point to one of that device's documents; a location or house-manual
  link shows the location's essentials. Never: receipts and warranty papers,
  prices, sellers, serial numbers, assignees, search, Ask or other AI text, other
  spaces, or anything an editor can change. Pages carry `noindex`, no cookies, no
  referrer, and are not cached.
- **Keeping track:** the card lists the links made there with status, expiry, view
  count and last view; *View log* shows when it was opened, what (shared page, manual
  pages, PDF download) and a coarse browser and system (no IP addresses). *Revoke*
  stops a link at once. A device moved to another space loses its links.
- **`manualhive restore` revokes every share link and technician pass in the
  backup**, also those that were still active when the backup was taken: the backup may
  be older than a revocation, and a restored copy may run next to the original. It
  prints how many it revoked, and *Manage → Settings → Share links* shows it (until
  you dismiss the notice). Make new links for anyone who still needs one.
- **Other restores do not revoke links.** A Home Assistant backup restore, an Unraid
  appdata restore or a copied data folder looks like any other start to Manual Hive.
  After such a restore, open the cards where links were made (or *Manage → Settings →
  Share links*, switch off) and revoke every link that should no longer work.
- **Behind a reverse proxy,** set `MANUALHIVE_TRUSTED_PROXIES` to the proxy's address.
  Otherwise every guest seems to come from the proxy, and 30 wrong `/s/...` addresses
  within 10 minutes (anyone's) lock out **all** guests for the rest of that window.

## Technician pass

A technician pass is a share link for one repair visit to one device. On the device
page, pick *Technician pass* in the *Share links* card, say who it is for (e.g. "Bosch
customer service"), how long it works (1 day to 2 weeks, 1 week preselected), add an
optional note ("the fault started after the power cut", up to 1,000 characters) and
whether to include the manual pages. It is shown once, listed with the type
*Technician pass*, logged and revocable like any share link, and switched on and off
with them.

The technician sees the device's nameplate photo (re-encoded on every request, without
GPS or other photo metadata), brand, model, **serial number**, type and location, your
note, the fault history from the device log (date, kind and description; descriptions
that mention an amount, the seller or the name of anyone in the household are replaced
by "[redacted]": usernames, display names and each part of them, short ones such as
"Bo" only when written with a capital, so "max spin" stays readable, and generic
account names such as "admin" never count; never the cost, who did the work or who
wrote it), the pinned pages (linked when the manual pages are included) and the
official links. Serial number and nameplate photo appear only on a technician pass and
only for its own device; ordinary share links never show them. A pass shows no house
essentials, household notes, receipts, warranty papers, prices or names: household
names in the device name and location are replaced too ("Ben's room" is shown as
"[redacted]'s room").
