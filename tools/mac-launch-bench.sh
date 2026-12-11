#!/bin/sh
# Launch timing on macOS, measured from just before exec:
#   pre-main  = exec + dyld (loading AppKit and friends) until mded's main() starts
#   frame     = until the first frame is on the window
#   tools/mac-launch-bench.sh BINARY FILE [RUNS]
B="$1"; F="$2"; N="${3:-5}"
for i in $(seq "$N"); do
    pkill -x quire 2>/dev/null; sleep 0.5
    perl -MTime::HiRes=time -e '
        my ($b, $f) = @ARGV;
        $ENV{MDED_TRACE} = 1;
        my $t = time;
        my $pid = fork();
        if (!$pid) { open STDERR, ">", "/tmp/mded-bench.log"; exec $b, $f; }
        sleep 1.5;
        open my $l, "<", "/tmp/mded-bench.log";
        my ($app_ms, $app_wall, $ff_wall);
        while (<$l>) {
            ($app_ms, $app_wall) = ($1, $2) if /^mac app\s+([\d.]+) ms wall ([\d.]+)/;
            $ff_wall = $1 if /^mac first frame.* wall ([\d.]+)/;
        }
        my $main = $app_wall - $app_ms / 1000;
        printf "pre-main %5.1f ms   first frame %6.1f ms\n", ($main - $t) * 1000, ($ff_wall - $t) * 1000;
    ' "$B" "$F"
done
pkill -x quire 2>/dev/null
