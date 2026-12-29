[← Documentation index](../README.md)

# Highlights and sticky notes

In the viewer, open *This page* (the side panel; a sheet on phones) and choose
*Highlight text* or *Add sticky note*:

- **Highlight:** select words on the page with the mouse or a long press, or select them
  in the page text field shown above the page (works with the keyboard and screen
  readers). Add an optional comment and press *Highlight*. Pages without text (a scan
  that could not be read) take sticky notes only.
- **Sticky note:** tap or click where the note goes (without that it goes to the top
  right corner), write the note and press *Save note*. Tap a note on the page to read
  it.

Highlights and notes are stored in the database, never in the PDF. Everyone who can see
the document in its space sees them, with author and date; tick **Only for me** and
only you see it, admins included. Admins can still read private ones in backups and the
database file itself. Editors (of the document's space) can add them and
change or delete the household's; private ones only their author. Readers see them but
cannot change them. When someone other than the author changes a household note, it
shows "edited by" with their name. The device page lists all of them across the
device's documents, each with a link to its page (a note on a page that re-processing
removed links to the last page and says so).

When a document is processed again (new OCR, another language) every highlight looks
for its text again by the quoted words and the words around them; if they are gone it
stays where it was and is marked *Position approximate*. Deleting a document deletes its
highlights and notes; moving it to another space takes them along. They are not shown
on share links, technician passes, the read-only home-network mode or to AI and MCP
assistants. Backups contain all of them, private ones included. The export
(`annotations.json` and the device pages) contains the household's; private ones only
when an admin ticks **Include private annotations** next to *Refresh offline copy now*
in *Manage → Settings* (off by default; the choice is kept for the nightly export),
because the export is often copied to shared drives. Limits: 2,000 characters per comment or note, 100
per person per page; invisible text-direction characters are refused.
