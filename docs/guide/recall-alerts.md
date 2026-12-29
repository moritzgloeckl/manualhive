[← Documentation index](../README.md)

# Recall alerts

Off by default. An admin turns it on under *Manage → Recalls* (or *Settings → Internet
access → Product recall checks*). Once a week Manual Hive then downloads the recall
lists of the **US Consumer Product Safety Commission** (CPSC) and the **European
Commission's Safety Gate** and compares them with your devices' brand, model and
barcode, here on your server. Nothing about your devices is ever sent: the CPSC is
asked for "recalls published between these dates", Safety Gate for its weekly
reports. Every request is in *Manage → Internet activity* under `recall`.

- **Suggestions, never automatic.** A match appears as a *possible recall* card on the
  device page and in *Manage → Recalls*, for admins and editors of the device's
  space. *Yes, this is our device* confirms it: everyone who can see the device then
  sees it prominently. *Not our device* dismisses it for good: that recall is never
  suggested again for that device, unless an admin restores it (*Manage → Recalls →
  Dismissed*). Each card shows the source ("Source: U.S. CPSC" or "Source: European
  Commission – Safety Gate"), the date, the hazard and remedy, a link to the official
  notice (only https pages on cpsc.gov, saferproducts.gov or ec.europa.eu; any other
  link in a notice is dropped) and the model text that matched, highlighted.
- **How matching works (conservative):** a barcode (a custom field whose name has the
  word EAN, GTIN, UPC or Barcode, e.g. "EAN-13") equal to one in the notice is a strong match. Otherwise
  the device's brand must appear in the notice's brand, manufacturer, title or product
  name (plus a few known spellings, and the brand aliases you set), and its model
  number must be in the notice: the same model is *likely*, the same series (e.g.
  `KDTM354` vs `KDTM354DSS`, or `JGB860xx`) *possible*. Brand alone is never shown. A
  device bought more than a year after the recall is shown as less likely. Devices
  without a brand and a model (or a barcode) are never matched.
- **No match does not mean safe.** Model numbers in recall notices are mostly free text,
  so matches are missed; always check the official notice. Manual Hive is not
  affiliated with either agency.
- **Notifications:** a new suggestion is sent once per device and recall to the
  channels carrying *Possible product recalls* (existing channels that carry manual
  link changes get it too). Personal channels reach admins and editors of the
  device's space only.
- **Who sees what:** readers and the home-network read-only mode see confirmed recalls
  only; share links, technician passes, MCP and Home Assistant show none.
- **When a source fails** (the Safety Gate downloads are undocumented and may change
  without notice), *Manage → Recalls* shows "Source unavailable" with the error and the
  last success; nothing else is affected and it is tried again at the next weekly run.
  Admins can press *Check now* (at most every ten minutes). Each source can be left out.
  A due weekly check waits while documents are being processed (shown there), but not
  longer than two days. `MANUALHIVE_RECALL_CPSC_URL` and
  `MANUALHIVE_RECALL_SAFETY_GATE_URL` point the check at a mirror, which may be on the
  local network.
- **Size and memory:** the first run reads two years of CPSC recalls and the last year
  of Safety Gate reports (about 60 requests, 2 seconds apart); later runs a few
  requests. Answers are read one at a time under size caps, and the weekly run waits
  while documents are being processed, so it never adds to an import's memory peak.
  Measured with `MEASURE_RECALL=1 scripts/measure.sh` (fake sources with more data than
  the real ones, 200 devices): peak about 54 MiB during the check.
- **Data and licences:** CPSC recall data is in the public domain. Safety Gate data is
  © European Union, reused under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)
  (Commission Decision 2011/833/EU); Manual Hive keeps only some fields and no
  pictures. Trade marks in the notices belong to their owners.
- **Mirrors and tests:** `MANUALHIVE_RECALL_CPSC_URL` and
  `MANUALHIVE_RECALL_SAFETY_GATE_URL` point the check at other addresses.
