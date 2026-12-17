`i3-*.json` are generated from i3 4.25.1's test suite (BSD-3-Clause, © Michael Stapelberg and contributors):

    ./dev perl crates/ri3-config/tests/fixtures/extract-i3-tests.pl i3/testcases/t/187-commands-parser.t \
        > crates/ri3-config/tests/fixtures/i3-commands-parser.json
    ./dev perl crates/ri3-config/tests/fixtures/extract-i3-tests.pl i3/testcases/t/201-config-parser.t \
        > crates/ri3-config/tests/fixtures/i3-config-parser.json

`i3-etc-config` and `i3-etc-config.keycodes` are i3 4.25.1's default configs, copied unchanged from
`i3/etc/config` and `i3/etc/config.keycodes` (same license).
