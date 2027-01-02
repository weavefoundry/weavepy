# libmimalloc-sys (WeavePy's copy)

This is `libmimalloc-sys` 0.1.49 from crates.io, reduced to what WeavePy
builds: `build.rs`, the bindings in `src/`, and the sources and headers of
mimalloc v3 under `c_src/mimalloc/v3`. Both are under the MIT license (see
`LICENSE.txt` and `c_src/mimalloc/v3/LICENSE`).

## What differs

Four things. The first is one function, `mi_free_block_local` in
`c_src/mimalloc/v3/src/free.c`. A block freed by the thread that owns its page
goes on the page's `free` list, where upstream puts it on `local_free`.

Upstream hands out every other block of a page before it reuses the one just
freed. A program that makes and drops small objects all the time, as Python
programs do, then walks through the whole page and takes a cache miss for
each object. With the change, an allocation gets the block freed last, which
is still in the cache. The two lists are otherwise treated alike: `free` is
taken from first, and `local_free` is moved to it when it runs out. The page's
`free_is_zero` flag is cleared, since a block that was in use isn't zeroed.

The order of reuse is easier to predict than upstream's. WeavePy doesn't
build mimalloc's `secure` mode, so upstream's order wasn't a protection it
relied on either.

The second is a condition in `_mi_page_retire`, in `page.c`. Upstream keeps an
emptied page for a while only if it's the one page of its size class. A loop
whose objects run over the end of a page then pays for a new page in every
turn. It fills the first page and takes a second one. It then frees an object
of the first, which puts that page back in the queue, and empties the second,
which goes back to the arena at once. That costs about 5,000 instructions a
turn, and whether a program has such a loop depends on where its objects
happen to lie: a longer environment variable can be enough. With the change,
a page of blocks up to 10 KiB is kept as well if it's the first in the queue.

The other two are in `build.rs`. `MI_ENABLE_LARGE_PAGES` is 0. Upstream keeps
blocks of 64 to 512 KiB in pages of 4 MiB, one page or more for each of its
size classes. A growing list or table passes through several of those classes
once, and what it leaves behind stays in their pages. With the setting off,
such a block gets memory of its own, which goes back when it's freed. The
allocation itself takes about a microsecond longer. Real packages peak 1%
lower, and a program that builds and drops large deques 26% lower.

`MI_SKIP_COLLECT_ON_EXIT` is defined. Without it, mimalloc goes through all
of a process's heap as the process ends, and gives each free piece back with a
system call of its own. That's for a library that's loaded and unloaded many
times; when a process ends, the system takes all of its memory at once.

## Updating

Copy the files listed above from the new release, apply the changes to
`mi_free_block_local` and `_mi_page_retire`, keep the settings in `build.rs`,
and keep this `Cargo.toml` in step with the release's.
