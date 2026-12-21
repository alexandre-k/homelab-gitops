-- Idempotent schema migration for the "Intelligent Wikipedia" RAG stack.
-- Target: PostgreSQL 18 (apps/postgresql) with pgvector >= 0.8.1.
-- Apply with the wiki_rag role (see final summary for the exact psql command).

-- Guard against OOM during HNSW index builds; cluster.yaml also sets this globally.
SET maintenance_work_mem = '512MB';

CREATE EXTENSION IF NOT EXISTS vector;

CREATE TABLE IF NOT EXISTS sources (
    id          BIGSERIAL PRIMARY KEY,
    title       TEXT NOT NULL,
    media_type  TEXT NOT NULL CHECK (media_type IN ('book', 'paper', 'comic', 'manga')),
    file_path   TEXT NOT NULL UNIQUE,
    metadata    JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS chunks (
    id              BIGSERIAL PRIMARY KEY,
    source_id       BIGINT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    page_number     INTEGER,
    chapter_or_arc  TEXT,
    content_md      TEXT NOT NULL,
    tsv             TSVECTOR GENERATED ALWAYS AS (to_tsvector('simple', content_md)) STORED,
    text_embedding  halfvec(1024),
    image_embedding halfvec(768),
    metadata        JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS wiki_pages (
    id          BIGSERIAL PRIMARY KEY,
    slug        TEXT NOT NULL UNIQUE,
    title       TEXT NOT NULL,
    body_md     TEXT NOT NULL,
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Lookup helper for chunk lists by source/page
CREATE INDEX IF NOT EXISTS chunks_source_page_idx
    ON chunks (source_id, page_number);

-- Full-text search index (language-agnostic 'simple' dictionary)
CREATE INDEX IF NOT EXISTS chunks_tsv_idx
    ON chunks USING gin (tsv);

-- Binary-quantized HNSW indexes keep RAM usage minimal (a few hundred MB
-- instead of multi-GB float vectors) across ~500k-1M chunks.
CREATE INDEX IF NOT EXISTS chunks_text_bq_idx ON chunks
USING hnsw ((binary_quantize(text_embedding)::bit(1024)) bit_hamming_ops)
WITH (m = 16, ef_construction = 64);

CREATE INDEX IF NOT EXISTS chunks_image_bq_idx ON chunks
USING hnsw ((binary_quantize(image_embedding)::bit(768)) bit_hamming_ops)
WITH (m = 16, ef_construction = 64);
