-- NodeSeek driver (docs/design.md §6): fixed RSS or web-scraping source, optional sealed Cookie for web scraping.
ALTER TABLE feeds ADD COLUMN nodeseek_mode TEXT CHECK (nodeseek_mode IN ('rss','web'));
ALTER TABLE feeds ADD COLUMN cookie_enc BLOB;
