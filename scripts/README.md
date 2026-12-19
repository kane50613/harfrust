## Generators

`harfrust/scripts` now only contains generators that are maintained in this
repo. The Unicode/OT table generators shared with HarfBuzz live in `~/harfbuzz/src`
and should be run from there.

For regenerating the Rust-side shared Unicode/OT tables, use the wrapper
makefile in this directory. It assumes HarfBuzz lives in `~/harfbuzz` by
default and can be overridden with `HARFBUZZ_DIR=...`.

Local generators in this repo:

```sh
bash bump-version.sh 0.6.0

python3 ./gen-shaping-tests.py

python3 ./gen-shaping-tests.py /path/to/harfbuzz
```

`gen-shaping-tests.py` assumes HarfBuzz is in `~/harfbuzz` by default. If
`~/harfbuzz/builddir/util/hb-shape` is missing but `~/harfbuzz/builddir`
exists, it will run `ninja -C ~/harfbuzz/builddir` first.

HarfBuzz-owned generators used by `harfrust`:

```sh
make -f update-unicode-tables.mk

make -f update-unicode-tables.mk hb-refresh

make -f update-unicode-tables.mk HARFBUZZ_DIR=/path/to/harfbuzz
```

### Repack Unicode data and language tags

The Makefile saves HarfBuzz's Rust output in `harfrust/tests/reference`.
The generators and the exhaustive lookup tests read the same reference data.
Commit the updated references alongside their packed tables.

To repack the checked-in reference without a HarfBuzz checkout, run these
commands from `scripts`:

```sh
make -B -f update-unicode-tables.mk -o ../harfrust/tests/reference/ucd_table.rs ../harfrust/src/unicode/ucd_table.rs
make -B -f update-unicode-tables.mk -o ../harfrust/tests/reference/tag_table.rs ../harfrust/src/tag_table.rs
```
