-- ------------------------------------------------------ clean page text ----
-- PDFium marks a hyphen at a soft line break with U+0002 (shown as "⌧" on
-- some devices: "ordnungsge⌧mäßen"); some PDFs carry U+00AD SOFT HYPHEN.
-- New text is cleaned when stored (manualhive_core::clean_text); this joins
-- the word halves in text stored before. The search_queue triggers (0002)
-- queue every changed page, so the index is rebuilt from the clean text.
UPDATE pages
   SET text = replace(replace(replace(replace(replace(replace(text,
                  char(2) || char(13) || char(10), ''),
                  char(2) || char(10), ''),
                  char(2), ''),
                  char(173) || char(13) || char(10), ''),
                  char(173) || char(10), ''),
                  char(173), '')
 WHERE instr(text, char(2)) > 0 OR instr(text, char(173)) > 0;

-- Word boxes are JSON: U+0002 is written as the escape \u0002, U+00AD as is.
UPDATE pages
   SET words = replace(replace(words, '\u0002', ''), char(173), '')
 WHERE instr(words, '\u0002') > 0 OR instr(words, char(173)) > 0;
