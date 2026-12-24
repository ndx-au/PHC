# Local example

From the repository root, run `target/release/phc serve examples/hello/phc.toml`
and open <http://127.0.0.1:8080>. The example uses in-memory SQLite, a private
session counter and a CSRF-protected form. It binds only to loopback, creates no
application database files, and uses the default private session location. Stop
with Ctrl-C. This is a local demonstration, not a production deployment template.
