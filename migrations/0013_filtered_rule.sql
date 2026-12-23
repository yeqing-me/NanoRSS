-- The filter rule that hid each filtered entry, serialized as FilterRule JSON. Existing rows keep NULL until
-- the filter is applied again.
ALTER TABLE filtered_entries ADD COLUMN matched_rule TEXT;
