# orbit

Prints the services listed in a config file as a table.

```sh
cargo run -- orbit.conf
```

```text
NAME     HOST       PORT
api      10.0.4.12  8080
auth     10.0.4.13  8443
search   10.0.4.21  9200
metrics  10.0.4.30  9090
```

## Config file

One service per line, `name = host:port`. Blank lines and lines that
start with `#` are skipped.
