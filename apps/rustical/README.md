# RustiCal: calendars, task lists and contacts

[RustiCal](https://github.com/lennart-k/rustical) is a CalDAV/CardDAV server in Rust.
One server holds calendars and task lists (CalDAV `VTODO`, e.g. Tasks.org, DAVx5,
Thunderbird, Apple Reminders) and address books. Everything is one SQLite file in
`/external/app-data/rustical/db.sqlite3`.

- LAN: `https://rustical.home.arpa` (needs the home-arpa CA trusted on the device)
- Internet (opt-in): `rustical.packetwraith.site`, commented out in `apps/cloudflare/helmrelease.yaml`

## First start

1. Merge; Flux creates the `rustical` namespace.
2. Create your account (no sign-up page exists, so this is the only way in):
   ```bash
   kubectl -n rustical exec -it deploy/rustical -- /usr/local/bin/rustical principals --help
   ```
   and create a principal with a password.
3. Open `https://rustical.home.arpa`, sign in, and make one app token per device
   (phone, laptop). Apple devices: download the configuration profile from the
   app token section.
4. Clients: DAVx5 can use "Login with Nextcloud" (it makes the token itself);
   others use the server URL, your user id and the app token.
5. For sync away from home, uncomment the `rustical.packetwraith.site` route.

## Sign-in

Plain passwords for the web frontend; apps always use app tokens, OIDC or not
(no calendar app can do an OIDC login). To move the frontend to OpenID Connect
later, TinyAuth (already running, v5.1+ is an OIDC server) avoids a new service;
Dex works the same way. See the comments in `configmap.yaml`.

## Vikunja

Vikunja, the earlier task manager, was removed from the repo on Dec 24, 2026; its tasks
were not moved. Its data folder, `/external/app-data/vikunja`, is still on the node
(app-data never deletes folders). Delete it by hand only when you're sure you won't
need it; copy the whole folder if you keep a backup, `vikunja.db-wal` included,
since most of the data is in that file.
