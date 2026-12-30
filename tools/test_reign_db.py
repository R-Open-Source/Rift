"""Run store tests exclusively on a disposable local PostgreSQL cluster."""

import os
from pathlib import Path
import subprocess
import sys

sys.path.insert(0, str(Path(os.environ["REIGN_SOURCE"]) / "tests"))
from pg import Lab

if __name__ == "__main__":
    os.umask(0o077)
    base = ["cargo", "test", "--locked", "-p", "rift-reign-server", "--"]
    listing = subprocess.check_output([*base, "--ignored", "--list"], text=True)
    cases = [
        line.removesuffix(": test")
        for line in listing.splitlines()
        if line.endswith(": test")
    ]
    assert len(cases) >= 4
    with Lab() as pg:
        for case in cases:
            subprocess.run(
                [*base, "--ignored", "--exact", case],
                env=dict(os.environ, RIFT_TEST_PG=pg.new_database()),
                check=True,
            )
