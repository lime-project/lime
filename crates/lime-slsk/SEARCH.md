# How Lime searches Soulseek

Behaviour modelled after observing Nicotine+'s search. We studied what it
does and why; the code in `query.rs`, `results.rs`, `throttle.rs`,
`wishlist.rs` and the client engine is our own.

## What a search sends

A Soulseek search is one server message carrying a token and a text. The
server hands the text to every peer through the distributed network, and each
peer that has matching files connects to us and sends a result message tagged
with that token. Peers match **whole words**: they split their file paths at
punctuation and look up every word of the query. They skip files with a word
that the query excludes with `-word`, and many of them treat `*word` as "a word
ending in word".

So the text we send matters:

- **Symbols become spaces.** `AC/DC - Back in Black (Remastered)` is sent as
  `AC DC Back in Black Remastered`. Some clients answer nothing at all when the
  query carries brackets, slashes and the like. Splitting the words the same
  way peers do also finds more files.
- **One-letter scraps of a split word are dropped** when a longer piece
  remains. `Don't` is sent as `Don` and `Jay-Z` as `Jay`. Peers index "Don't"
  as the two words "don" and "t", so leaving out the scrap only widens the
  search. The results are still checked against the full word (see below).
- **Each word is sent once.**
- **`-word` and `*word` are sent as they are**, so peers can apply them.
- **`"quoted phrases"`** are sent as separate words and checked as a phrase on
  our side.
- **Filters are never sent** (see the syntax below).
- A query left with no plain word (only exclusions or filters) is not sent:
  peers answer nothing to it. If the text is nothing but symbols (`!!!`), it is
  sent as typed.

Global, user, room and wishlist searches all build their text this way.

## What we accept

- **Results are checked against the query.** Some peers answer loosely or
  wrongly. A file is kept only if its full remote path contains every word of
  the query. The check uses Lime's folded matching, so "beyonce" matches
  "Beyoncé", "asap" matches "A$AP" and "acdc" matches "AC-DC". The path must
  also contain every phrase and partial word, and no excluded word. An
  exclusion has to match a whole word: `-live` drops "Live at Wembley" but not
  "Oliver". `SearchStats::mismatched` counts the dropped files.
- **One entry per user.** A user who answers again only adds files they hadn't
  sent before, with fresher slot, speed and queue figures.
- **Result cap.** At most `max_search_results` files (default 5000) are kept
  per search. After that, answers are skipped without being decompressed.
- **Late results are welcome.** A search keeps collecting until the UI ends it,
  which the GUI does when a new search starts. Nothing expires on a timer.
- **Connections that only delivered results are closed soon after.** During a
  popular search hundreds of peers connect within seconds. Holding each
  connection open until it goes idle would exhaust Lime's connection cap, and
  later peers would be turned away. A connection that has carried only search
  results, with no download, upload or browse in progress with that user, is
  closed `search_linger` (3 s) after its last result.
- Answers from peers we didn't connect to ourselves (direct inbound
  connections) are accepted for search results only, as before.

## Rate limit

The server disconnects, and may ban, clients that search too often. Lime's
limit is its own conservative choice: at most 12 searches in any 60 seconds,
at least 1 second apart (`search_limit` / `search_window` / `search_gap`).
Searches over the limit wait in a queue instead of being dropped. The UI gets
`Event::SearchQueued` with the wait time, and a queued search that is ended is
never sent. The GUI's extra spelling variant (for example "A$AP" for "asap")
counts toward the limit, and is only sent when its words differ from the main
query.

## Wishlist

After login the server sends a wishlist interval (`WishlistInterval`, in
seconds; often about 12 minutes). Lime keeps a list of wishes. Each time a full
interval has passed, it sends the next wish in turn as a `WishlistSearch`: one
wish per interval, round robin. The first wish goes out one interval after the
server's message. An interval of 0 switches wishlist searches off. Every run of
a wish reuses the same token, so its results build up, de-duplicated, in one
result set.

The owner can also order the wishes and hold one back until a given time
(`Client::set_wishlist_plan`): each turn goes to the next wish in that order
that isn't held. `Client::wishlist_next_due` says when the next one goes out.

In the GUI, Preferences ▸ Soulseek ▸ Advanced ▸ "Keep looking for albums with
missing songs (wishlist)" (off by default) turns the albums from the Missing
view's last check into wishes ("artist album"); the size next to it chooses
how many (50, 100, 200 (the default), 500 or all). With one wish per interval
a long list takes a while to go round (200 albums × 12 min ≈ 40 h), so
`crates/lime/src/slsk/wish.rs` decides:

- **Which albums.** The most wanted, by weight: 1 + the have/total ratio,
  + up to 0.5 for few missing songs, + up to 1 while the album is new to the
  Missing view (fading over a week).
- **In what order.** Albums never searched first, then the longest wait
  since the last search (multiplied by the weight), so the list rotates
  fairly and wanted albums come round a little more often.
- **Not again too soon.** An album searched less than 60 intervals ago
  (12 h at the usual interval) is held back.
- **Left out.** Dismissed and complete albums (they are not in the Missing
  view), and albums with a fresh find.

The Missing view's header says how it is doing, e.g. "Wishlist: 200 albums ·
next search in 7 min · each album about every 40 h".

### Found on Soulseek

Results of a wish, or of "Search Soulseek" on a Missing album (or the same
words typed), are matched against the album's missing songs with
`match_tracklist`, after the user's own filters (lossless, bitrate, quality,
free slot, queue). A folder counts when it has every missing song; complete
folders (at least as many songs as the release) rank first, then free slot,
then score. The album card then shows a lime "Found on Soulseek: 2 complete
folders · FLAC 16/44.1 · best from harbourfan, free slot" row with Show
results (the search view with those folders, no new search), Download best
(the top folder, whole, through the normal checked download) and Details
(the raw facts). The sidebar's Missing row shows the number of found albums
in lime. Finds are kept in `%APPDATA%\Lime\soulseek-wishlist.json` with their
time and expire after 7 days, or when the album is complete: after a found
download was delivered and imported, Lime checks the albums again.

Demo against the loopback mock (scratch profile only): `LIME_SLSK_MOCK=1`
plus `--open-dialog wish-demo` (see `wish/demo.rs`); the mock's wishlist
interval is 20 s (`LIME_SLSK_MOCK_WISH`).

## Search-box syntax

| Typed | Meaning |
|---|---|
| `word` | the path must contain it (sent) |
| `-word` | leave out paths with this whole word (sent) |
| `*part` | some word contains `part` (sent) |
| `"two words"` | the words appear together in this order |
| `bitrate>=320`, `br<256`, `kbps=320` | bitrate in kbps |
| `size<50mb`, `size>1.5gb`, `size=30mb` | file size (bare number = MB; `=` within 1 %) |
| `length>3:00`, `len<=10:00`, `length>200` | duration (m:ss, h:mm:ss or seconds) |
| `bits>=24`, `khz>=96` | bit depth, sample rate |
| `ext:flac`, `ext:flac,mp3`, `ext:lossless`, `ext:lossy` | format |
| `slot:free` (or `freeslot`) | only users with a free upload slot |
| `queue<10` | only users with a short queue |
| `user:name` | only this user |

Operators are `>= <= > < = !=`. `key:value` means "at least", except
`queue:N`, which means "at most". A file that doesn't report a value (for
example FLAC without a bitrate) passes that condition. In the album view a
folder stays only if all its songs pass. In the files view only the failing
songs are hidden. A plain `flac` stays a search word, since folder names like
"[FLAC]" make it a useful one.

## Distributed network

Searches reach peers through the server and the distributed tree, so joining
the tree does not give us more results. It helps other people's searches reach
our shares. Lime joins when sharing is on, as before. Nicotine+ also limits its
number of child peers using the server's ParentMinSpeed and ParentSpeedRatio
values. Lime keeps a fixed `max_children` for now.
