#!/usr/bin/env perl
# Extracts the (input, expected output) pairs from i3's parser tests
# (i3/testcases/t/201-config-parser.t and 187-commands-parser.t) into JSON,
# by running the test file with stubbed test functions.
#
#   ./dev perl crates/ri3-config/tests/fixtures/extract-i3-tests.pl i3/testcases/t/187-commands-parser.t
use strict;
use warnings;
use JSON::PP;

my $file = shift or die "usage: $0 <i3 test file>\n";
open my $fh, '<', $file or die "$file: $!\n";
my $src = do { local $/; <$fh> };

$src =~ s/^use i3test.*$//m;
$src =~ s/^use IPC::Run.*$//m;
$src =~ s/^sub parser_calls \{.*?^\}\n//ms;

my @cases;
{
    no strict 'refs';
    no warnings 'redefine';
    *{'main::parser_calls'} = sub { return { input => $_[0] } };
    *{'main::is'} = sub {
        my ($got, $expected, $name) = @_;
        push @cases, { name => $name, input => $got->{input}, expected => $expected };
    };
    *{'main::done_testing'} = sub { };
}

eval "no strict; no warnings;\n$src\n1;" or die $@;
print JSON::PP->new->canonical->pretty->encode(\@cases);
