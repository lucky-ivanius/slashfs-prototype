#!/usr/bin/perl
# Takes a flock() lock and an fcntl() byte-range lock on a file, the two lock kinds macOS apps use.
# Usage: locktest.pl <file>
use strict;
use warnings;
use Fcntl qw(:DEFAULT :flock F_SETLK F_WRLCK F_UNLCK SEEK_SET);
use Time::HiRes qw(time);

my $path = shift or die "usage: $0 <file>\n";
sysopen(my $fh, $path, O_RDWR | O_CREAT) or die "open $path: $!\n";

my $t = time;
my $ok = flock($fh, LOCK_EX | LOCK_NB);
printf "flock(LOCK_EX|LOCK_NB): %s (%.0f ms)\n", $ok ? "ok" : "failed: $!", (time - $t) * 1000;
flock($fh, LOCK_UN) if $ok;

# struct flock on macOS: off_t l_start, off_t l_len, pid_t l_pid, short l_type, short l_whence
$t = time;
my $lk = pack("q q l s s", 0, 0, 0, F_WRLCK, SEEK_SET);
$ok = fcntl($fh, F_SETLK, $lk);
printf "fcntl(F_SETLK, F_WRLCK): %s (%.0f ms)\n", $ok ? "ok" : "failed: $!", (time - $t) * 1000;
my $unlk = pack("q q l s s", 0, 0, 0, F_UNLCK, SEEK_SET);
fcntl($fh, F_SETLK, $unlk) if $ok;

# O_EXLOCK is what Cocoa's file coordination and many Apple apps pass to open().
$t = time;
$ok = sysopen(my $fh2, $path, O_RDONLY | O_EXLOCK | O_NONBLOCK);
printf "open(O_EXLOCK): %s (%.0f ms)\n", $ok ? "ok" : "failed: $!", (time - $t) * 1000;
