CREATE TABLE spaces(
  ns TEXT PRIMARY KEY, identity BLOB NOT NULL, revision INTEGER NOT NULL DEFAULT 0, envelope TEXT
);
CREATE TABLE devices(
  ns TEXT NOT NULL REFERENCES spaces(ns), public BLOB NOT NULL,
  name TEXT NOT NULL, owner INTEGER NOT NULL CHECK(owner IN (0,1)), PRIMARY KEY (ns,public)
);
CREATE UNIQUE INDEX one_owner ON devices(ns) WHERE owner = 1;
CREATE TABLE invitations(
  ns TEXT PRIMARY KEY REFERENCES spaces(ns), temporary BLOB NOT NULL, expires INTEGER NOT NULL, capsule TEXT
);
CREATE TABLE receipts(
  ns TEXT NOT NULL REFERENCES spaces(ns), id TEXT NOT NULL, digest TEXT NOT NULL,
  version INTEGER NOT NULL, created INTEGER NOT NULL, PRIMARY KEY (ns,id)
);
