-- NodeSeek web scraping cutoff: posts below the cursor were already on the sorted front page when the
-- subscription started and are not backfilled. Existing web feeds start from their oldest stored post ID.
ALTER TABLE feeds ADD COLUMN nodeseek_cursor INTEGER;
UPDATE feeds SET nodeseek_cursor = COALESCE(
    (SELECT MIN(CAST(substr(dedupe_key, 4) AS INTEGER))
       FROM entries WHERE feed_id = feeds.id AND dedupe_key LIKE 'id:%'),
    (SELECT MIN(CAST(substr(dedupe_key, 4) AS INTEGER))
       FROM entry_tombstones WHERE feed_id = feeds.id AND dedupe_key LIKE 'id:%')
) WHERE nodeseek_mode = 'web';
