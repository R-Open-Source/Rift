CREATE TABLE spaces (
  ns TEXT PRIMARY KEY,
  identity BYTEA NOT NULL,
  revision BIGINT NOT NULL DEFAULT 0 CHECK (revision >= 0),
  envelope TEXT,
  CHECK ((revision = 0) = (envelope IS NULL))
);
CREATE TABLE devices (
  ns TEXT NOT NULL REFERENCES spaces(ns),
  public BYTEA NOT NULL CHECK (octet_length(public) = 32),
  name TEXT NOT NULL, owner BOOLEAN NOT NULL,
  enrolled BIGINT GENERATED ALWAYS AS IDENTITY,
  PRIMARY KEY (ns, public)
);
CREATE UNIQUE INDEX one_owner ON devices(ns) WHERE owner;
CREATE TABLE invitations (
  ns TEXT PRIMARY KEY REFERENCES spaces(ns),
  temporary BYTEA NOT NULL CHECK (octet_length(temporary) = 32),
  expires BIGINT NOT NULL, capsule TEXT
);
CREATE TABLE receipts (
  ns TEXT NOT NULL REFERENCES spaces(ns),
  id TEXT NOT NULL, digest TEXT NOT NULL,
  version BIGINT NOT NULL CHECK (version > 0),
  created BIGINT NOT NULL,
  PRIMARY KEY (ns, id)
);
