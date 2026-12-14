# A tuner that remembers: tried, not shipped

The idea: remember per server how many connections worked, and start there instead of at 8, with the present
tuner still running as the safety net. Remembered per host would be a hash with a local random salt, capped in
number, deletable in Setup, never sent anywhere. Nothing of this is in the program, because the numbers below
do not show a clear win.

## How it was measured

`scripts/tuner-sweep.sh <first seed> <servers> [visits]` runs the real `Tuner` in virtual time (a tick every
250 ms) against made-up servers. Each server has its own link speed (5 to 500 MB/s), a per-connection cap on half
of them (0.3 to 20 MB/s), a connection limit on 40 % (2 to 20, refused beyond it), a ramp-up per connection (0.2 to
3 s), noise (2 to 15 %) and a file of 100 to 2000 MB. Every server is visited 6 times in a row. Two ways to start a
visit are compared with the present one (always 8):

- remember: start where the previous visit to that server settled;
- thompson: Thompson sampling over the starting counts within a factor of two of the last settled one.

No setting was tuned on the seeds of the final run: a first run on seeds 1 to 200 only checked that the sweep works.

## Result on 1,000 servers, seeds 1,000,000 to 1,000,999 (6,000 visits)

| | mean visit | visits faster by more than 2 % | slower by more than 2 % | worst visit | servers better / worse |
|---|---|---|---|---|---|
| present | 52.45 s | | | | |
| remember | 52.18 s (-0.5 %) | 1,080 | 19 | 1.09 times | 205 / 3 |
| thompson | 52.26 s (-0.4 %) | 999 | 174 | 1.50 times | 192 / 29 |

(Run: `scripts/tuner-sweep.sh 1000000 1000 6`.)

## Decision

Left out. The bar was: never lose beyond noise on the existing bench, and win clearly over a sweep of at least 1,000
simulated servers. Remembering gains about half a percent on average (a faster start matters on short files and on
servers that refuse connections, and little on long ones), loses on 3 servers of 1,000 and up to 9 % on a visit, and
Thompson sampling loses more often than it wins by much. A half percent is not clear, and the existing bench
(`bench/bench.py`, real downloads) was not run for a change that did not pass the simulation first. If a
later look finds a population of servers where the start matters more (many short files from refusing servers), the
sweep above is the place to try it again.
