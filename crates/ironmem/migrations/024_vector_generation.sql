-- Changes are recorded in the same transaction as the vector mutation.
-- An all-zero byte blob cannot be indexed. Other encodings, including IEEE
-- negative zero, conservatively invalidate the index.
CREATE TABLE vector_generation (singleton INTEGER PRIMARY KEY CHECK (singleton = 1), generation INTEGER NOT NULL);
INSERT INTO vector_generation VALUES (1, 0);
-- SQLite REPLACE can remove conflicting rows without firing DELETE triggers
-- when recursive_triggers is off. Account for an indexed row displaced by a
-- insert before it disappears. NEW.rowid can be -1 when not specified;
-- a collision with an actual -1 row can cause a harmless extra refresh.
CREATE TRIGGER vector_generation_replace BEFORE INSERT ON drawers
WHEN EXISTS (
    SELECT 1 FROM drawers AS existing
    WHERE (existing.id = NEW.id OR existing.rowid = NEW.rowid)
      AND existing.embedding IS NOT zeroblob(length(existing.embedding))
 ) BEGIN
    UPDATE vector_generation SET generation = generation + 1 WHERE singleton = 1;
END;
CREATE TRIGGER vector_generation_insert AFTER INSERT ON drawers
WHEN NEW.embedding IS NOT zeroblob(length(NEW.embedding)) BEGIN
    UPDATE vector_generation SET generation = generation + 1 WHERE singleton = 1;
END;
CREATE TRIGGER vector_generation_delete AFTER DELETE ON drawers
WHEN OLD.embedding IS NOT zeroblob(length(OLD.embedding)) BEGIN
    UPDATE vector_generation SET generation = generation + 1 WHERE singleton = 1;
END;
-- Identity changes need a separate generation increment: a local incremental
-- insert must not mistake the replacement of an old index entry for a single
-- newly added vector, whether or not a different row was displaced.
CREATE TRIGGER vector_generation_identity_before_update BEFORE UPDATE ON drawers
WHEN OLD.id IS NOT NEW.id OR OLD.rowid IS NOT NEW.rowid BEGIN
    UPDATE vector_generation SET generation = generation + 1 WHERE singleton = 1;
END;
-- An id or rowid change can itself displace a different indexed row under
-- UPDATE OR REPLACE, even when the updated row has a zero embedding.
CREATE TRIGGER vector_generation_update AFTER UPDATE ON drawers
WHEN OLD.id IS NOT NEW.id OR OLD.rowid IS NOT NEW.rowid
 OR (OLD.embedding IS NOT NEW.embedding
     AND (OLD.embedding IS NOT zeroblob(length(OLD.embedding))
          OR NEW.embedding IS NOT zeroblob(length(NEW.embedding)))) BEGIN
    UPDATE vector_generation SET generation = generation + 1 WHERE singleton = 1;
END;
INSERT INTO schema_version (version) VALUES (24);
