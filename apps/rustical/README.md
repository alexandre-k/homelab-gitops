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

## Moving tasks off Vikunja

Vikunja left `apps/kustomization.yaml` on Dec 21 (dc3f260), so Flux removed its pod
and PVC. Its folder, `/external/app-data/vikunja` (`vikunja.db` + `files/`), stays on
the node: app-data never deletes folders. Nothing below deletes anything.

1. **See what there is.** On the node:
   ```bash
   sudo ls -la /external/app-data/vikunja
   sudo sqlite3 -readonly /external/app-data/vikunja/vikunja.db \
     "select count(*) from tasks; select id, title from projects;"
   ```
   No tasks: skip to step 6.
2. **Back up the folder** before anything reads it again:
   `sudo cp -a /external/app-data/vikunja /external/app-data/vikunja.bak-$(date +%F)`.
3. **Bring Vikunja back, LAN only, for the move:** uncomment `- vikunja` in
   `apps/kustomization.yaml`. The PVC's `app-data.home.arpa/path: vikunja` binds it to
   the same folder, so the tasks come back as they were.
4. **Copy the tasks.** Each Vikunja project is a CalDAV task list at
   `http://vikunja.home.arpa/dav/projects/<id>` (make a CalDAV token in Vikunja's
   settings). In RustiCal, make one task list per project, then either:
   - a few dozen tasks: add both servers in Thunderbird or Tasks.org and move them list by list;
   - more: a one-way copy script (read each `VTODO` from Vikunja, `PUT` it into the
     matching RustiCal list with an app token), run once, re-runnable without duplicates
     because each task keeps its `UID`.
   Title, description, dates, priority, done state, labels (as categories) and
   subtask links travel in the iCalendar data. Comments, attachments, kanban
   buckets and assignees have no CalDAV form and stay in Vikunja's backup.
5. **Check:** task counts per list match, open tasks show on the phone, a task
   ticked on the phone shows done in the frontend.
6. **Retire Vikunja** in a separate PR once you've used RustiCal for a while:
   remove `apps/vikunja`, its commented route, its `scripts/rotation.yaml` entry and
   doc rows. Keep the backup folder until you decide to delete it.
