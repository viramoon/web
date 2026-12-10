CREATE TABLE blog.posts (
    slug text COLLATE "C" PRIMARY KEY CHECK (
        char_length(slug) <= 80 AND slug ~ '^[a-z0-9]+(-[a-z0-9]+)*$'
    ),
    title text NOT NULL CHECK (char_length(title) <= 200 AND title ~ '[^[:space:]]'),
    summary text NOT NULL CHECK (char_length(summary) <= 600 AND summary ~ '[^[:space:]]'),
    author text NOT NULL CHECK (char_length(author) <= 120 AND author ~ '[^[:space:]]'),
    body text NOT NULL CHECK (octet_length(body) <= 262144 AND body ~ '[^[:space:]]'),
    status text NOT NULL DEFAULT 'draft',
    published_at timestamptz,
    CHECK ((status = 'draft' AND published_at IS NULL) OR
           (status = 'published' AND published_at IS NOT NULL AND isfinite(published_at)))
);

CREATE INDEX blog_posts_published ON blog.posts (published_at DESC, slug)
    WHERE status = 'published';
