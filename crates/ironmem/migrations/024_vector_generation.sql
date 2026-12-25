-- Changes are recorded in the same transaction as the vector mutation.
-- An all-zero byte blob cannot be indexed. Other encodings, including IEEE
-- negative zero, conservatively invalidate the index.
CREATE TABLE vector_generation (singleton INTEGER PRIMARY KEY CHECK (singleton = 1), generation INTEGER NOT NULL);
INSERT INTO vector_generation VALUES (1, 0);
CREATE TRIGGER vector_generation_insert AFTER INSERT ON drawers
WHEN NEW.embedding IS NOT zeroblob(length(NEW.embedding)) BEGIN
    UPDATE vector_generation SET generation = generation + 1 WHERE singleton = 1;
END;
CREATE TRIGGER vector_generation_delete AFTER DELETE ON drawers
WHEN OLD.embedding IS NOT zeroblob(length(OLD.embedding)) BEGIN
    UPDATE vector_generation SET generation = generation + 1 WHERE singleton = 1;
END;
CREATE TRIGGER vector_generation_update AFTER UPDATE OF id, embedding ON drawers
WHEN (OLD.id IS NOT NEW.id OR OLD.embedding IS NOT NEW.embedding)
 AND (OLD.embedding IS NOT zeroblob(length(OLD.embedding))
      OR NEW.embedding IS NOT zeroblob(length(NEW.embedding))) BEGIN
    UPDATE vector_generation SET generation = generation + 1 WHERE singleton = 1;
END;
INSERT INTO schema_version (version) VALUES (24);
