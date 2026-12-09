# Map apps: market research and launch plan

As of 2026-12-09. Living version: the Claude Doc this file was exported from.

## Summary

The main risk is legal and community rules, not the technology. Build both map apps as assistants that a person reviews, and sell the API to organizations, not to OSM hobbyists.

- **Park-map reconstruction is the less crowded niche.** Existing tools such as Map Warper and Allmaps georeference scanned maps but do not turn them into tagged OSM features. Photo-to-POI is crowded: Mapillary, Fotoshi, Overture, HERE and others already work on it.
- **Most physical park maps are copyrighted.** OSM needs written permission from the map owner before you trace one, so the app has to collect that permission or stay off OSM.
- **Bulk or AI uploads count as bot edits in OSM.** They need a documented plan, a dedicated account and community approval. One-at-a-time edits that a person checks avoid this.
- **OSM mappers will use it but rarely pay.** Park operators, municipalities, GIS consultants and location-data apps are the likely payers. Keep a free tier and an open client for mappers, and bill the API.
- **Gamify mapping with badges and challenges, and charge for cosmetics and sponsored challenges.** Leave out sats per edit and tokens: Bitcoin users distrust them, and OSM's organised-editing rules would cover them.
- **Validate in 4 to 6 weeks for under about $100.** Use a landing page, Lightning pre-paid credits on your existing ledger, posts on Stacker News, Nostr and the OSM forum, and set kill thresholds in advance.

## Competitors and existing tools

No tool found turns a photo of a physical park map into tagged OSM paths, benches and toilets. That gap is the clearest opening. The photo-to-POI space already has funded players.

| Tool | What it does | Price and model | Gap you could fill |
| --- | --- | --- | --- |
| [Map Warper](https://wiki.openstreetmap.org/wiki/MapWarper) and [Allmaps](https://allmaps.org/) | Georeference scanned maps so they can be shown as a layer in an editor | Free, open source | No vectorizing or tagging; tracing stays manual |
| JOSM PicLayer plugin ([OSM help thread](https://help.openstreetmap.org/questions/55733/use-of-mapwarper-for-tracing-publically-displayed-maps-for-parks-etc)) | Places a photo of a map over the editor so a mapper can trace it | Free | Manual, and for desktop power users only |
| [Mapillary](https://wiki.openstreetmap.org/wiki/Mapillary) (Meta) | Street-level imagery with AI-detected signs and objects shown in iD and JOSM | Free to use | Detects objects, not full POIs with names, hours and categories |
| [Panoramax](https://wiki.openstreetmap.org/wiki/Panoramax) | Federated, open street-level imagery; the OSM France instance is CC BY-SA 4.0 | Free, open source | No POI extraction listed on its wiki page |
| [Fotoshi](https://wiki.openstreetmap.org/wiki/Fotoshi) | Photo-first app that links photos to places, with STAC, GeoJSON and MCP APIs; Android since late October 2026 | Free, proprietary; API keys for larger use | Computer-vision POI extraction is only planned; some OSM members criticize its business model |
| [Every Door](https://wiki.openstreetmap.org/wiki/Every_Door) and StreetComplete | Mobile apps for surveying shops and answering small questions on the spot | Free, open source | Manual typing; no photo-to-tags step |
| [Overture Maps Places](https://docs.overturemaps.org/guides/places) | About 88 million open POIs from Meta, Microsoft, Foursquare and others; no OSM data | Free, CDLA Permissive 2.0 | Not usable in OSM without licence checks; freshness varies |
| [HERE](https://www.here.com/learn/blog/how-we-find-and-update-points-of-interest-from-street-level-imagery) and Zephr on [Mapillary](https://blog.mapillary.com/update/2026/05/21/giving-ai-a-sense-of-place-with-mapillary) | Extract and reposition POIs from street-level imagery at scale | Enterprise | Not aimed at small teams or OSM |

Mappers already use phone photos by hand: an [OSM diary from May 2026](https://www.openstreetmap.org/user/JD586/diary/408804) describes geotagged phone photos reviewed later in iD or JOSM, with no AI. That is the workflow your POI app would speed up.

## OSM licensing and community rules

A design where the user reviews and uploads each edit under their own account avoids most of these risks. Uploading directly from your server does not. This is a summary of OSM wiki pages, not legal advice.

| Risk | What the rule says | How to design around it |
| --- | --- | --- |
| Copyright on physical maps | Park maps made after 1989 are protected even without a notice, and council maps are often built on Ordnance Survey data; both need explicit permission ([OSM help](https://help.openstreetmap.org/questions/55733/use-of-mapwarper-for-tracing-publically-displayed-maps-for-parks-etc)) | Ask the uploader to confirm the source: own survey, public-domain map or written permission. Offer park operators a permission form as part of a paid package |
| AI or bulk uploads | AI agents that edit OSM count as bots ([AI agents](https://wiki.openstreetmap.org/wiki/AI_agents)). Automated edits need prior discussion, a wiki plan and a dedicated account, or they are treated as vandalism and reverted ([code of conduct](https://wiki.openstreetmap.org/wiki/Automated_Edits_code_of_conduct)) | Never upload on the user's behalf in bulk. Produce suggestions the user accepts one by one in an editor or in your app |
| Imports from external data | Imports need an ODbL-compatible licence, a wiki plan, local buy-in and a 14-day review on the forum ([import guidelines](https://wiki.openstreetmap.org/Import/Guidelines)) | Treat each park map as a source the user has rights to, not an import; if a municipality wants a full import, sell help with the import process |
| Share-alike on OSM data you serve back | Databases derived from OSM must stay ODbL; images, PDFs and printed maps are Produced Works you can license freely ([Produced Work guideline](https://osmfoundation.org/wiki/Community_Guidelines/Produced_Work_-_Guideline)) | Charge for the processing service and the speed, not for the data. API output that mixes in OSM data is published under ODbL with attribution |
| Photos of people and plates | Street photos hold personal data | Blur faces and plates before storing, and keep only the extracted tags by default |
| Community backlash | Fotoshi drew criticism for its business model on the OSM wiki | Publish the client as open source, keep a free tier for hobby mappers and say plainly what the paid API is for |

## API buyers and prices

Price the API per job, prepaid. The best public anchor is Google Place Details, which costs $5 to $20 per 1,000 lookups after a free monthly allowance ([Woosmap, June 2026](https://www.woosmap.com/blog/google-places-api-pricing)). Creating a new, checked POI from a photo is worth more than looking one up. The prices below are starting hypotheses to test, not market data.

| Buyer | What they would pay for | Likely willingness to pay | Starting price to test |
| --- | --- | --- | --- |
| Park operators, councils, campsites, zoos | A digital, routable map of their own site published to OSM and embeddable on their website | Highest; they already pay designers for paper maps | $50 to $200 per site, including help with permission and review |
| GIS consultants and small mapping agencies | Faster vectorizing of client paper maps | Medium; billed per project | $1 to $5 per map page through the API |
| Location apps (hiking, tourism, local search, delivery) | Fresh POIs with name, category, hours from photos | Medium; they already pay Google or Foursquare | $0.02 to $0.05 per photo processed |
| Bitcoin merchant maps and directories | Adding shops that accept Bitcoin from a photo of the shop front | Low to medium, but paid in sats and easy to reach | Same per-photo price, sold as credit packs |
| OSM hobby mappers | Saving time on surveys | Low; open-source culture | Free tier, for example 50 photos and 2 maps a month, with tips by zap |

The marginal cost per job is low because the models run on your own LLM gateway, so per-job prices mostly need to cover review effort, storage and support.

## Gamifying the mapping apps

Gamification fits OSM mappers when it rewards checked, accurate edits rather than edit counts. The patterns are already familiar: StreetComplete gives achievements and contribution statistics ([wiki](https://wiki.openstreetmap.org/wiki/StreetComplete)), and MapRoulette groups small fixes into community challenges ([wiki](https://wiki.openstreetmap.org/wiki/MapRoulette)).

| Mechanic | Fit with Bitcoin users | Fit with OSM mappers | Verdict |
| --- | --- | --- | --- |
| Badges, streaks and personal statistics | Good | Good; StreetComplete precedent | Free core |
| Park mapping challenges with a shared goal | Good | Good; MapRoulette precedent | Free core; a park operator can pay to sponsor a challenge for its site |
| Cosmetic extras and supporter packs paid in sats | Good; zaps are already normal on Nostr | Fair | Paid add-on |
| Leaderboards ranked by edit count | Fair | Poor; invites rushed edits | Rank by reviewed edits only, or leave out |
| Sats paid per edit, or a token | Poor; seen as a scam pattern | Poor; paid, coordinated editing has its own rules | Avoid |

A challenge with several people counts as organised editing in OSM. It needs a wiki activity page, a unique changeset hashtag and notice to the local community two weeks before it starts ([Organised Editing Guidelines](https://osmfoundation.org/wiki/Organised_Editing_Guidelines)). Build those steps into the challenge feature, so a sponsored challenge follows the rules by default.

## Payments with little admin

Start with the prepaid sats ledger you already run (`services/product-research`), and add a merchant of record only when card buyers show up.

| Stage | How people pay | Cost | Admin |
| --- | --- | --- | --- |
| Validation | Lightning invoices that top up prepaid credits on your ledger; API keys draw them down per job | Routing fees only | Lowest; no chargebacks or card data. Keep a simple sales log for tax |
| First card buyers | A merchant of record such as [Paddle](https://paddle.com/pricing) sells credit packs and handles sales tax and VAT | 5% + 50¢ per transaction | Low; they are the legal seller |
| Organizations | Invoice per site or per project, paid by bank transfer or Lightning | Bank fees | Higher; likely the point to register a business |

Check your country's rules on side income before the first sale: even without a company, sales income usually has to be declared.

## Channels and validation plan

Test willingness to pay, not interest: a prepaid credit or a paid pilot counts, a signup only counts toward gate 1.

| Channel | Audience | What to post | Cost |
| --- | --- | --- | --- |
| [Stacker News](https://nobsbitcoin.com/stacker-news-ships-territories) | Bitcoin builders | A launch post with a demo video and a link to buy Lightning credits | A small posting fee in sats, set per territory |
| Nostr | Bitcoin users | Short devlog clips and challenge results; take zaps as tips | Free |
| OSM Community Forum and an OSM diary | Mappers | What the tool does, that every edit is human-reviewed, and how map permission is handled; ask for feedback | Free; post as yourself, since AI agents may not post there |
| Local OSM chapters and weeklyOSM | Mappers and GIS people | A news item once the free tier works, and an invitation to the first park challenge | Free |
| Direct email to park operators, campsites and zoos | Paying organizations | Offer to digitize their own park map for free as a pilot, in exchange for permission and a quote | Your time |

```mermaid
flowchart LR
    P1["Weeks 1-2: Show the map apps<br/>Landing page per app<br/>Demo video on a real park<br/>Posts: OSM forum, SN, Nostr"] --> P2["Weeks 3-4: Charge for credits<br/>Lightning credit packs<br/>Email 30 park operators<br/>Offer 3 paid pilots"]
    P2 --> P3["Weeks 5-6: Run a map challenge<br/>One park, open to all<br/>Badges and stats<br/>Supporter pack in sats"]
    P1 --> G1{"Gate 1: 150 signups in total<br/>or 20 replies from orgs"}
    P2 --> G2{"Gate 2: 10 paying users<br/>or 1 paid park pilot"}
    P3 --> G3{"Gate 3: 50 mappers take part<br/>and 20 packs sold"}
    G1 --> D["Two of three gates pass: register and build.<br/>One or none: stop or pivot."]
    G2 --> D
    G3 --> D
```

Each two-week test has one pass mark set in advance; run them in order and stop early if the first two gates both fail. The gate numbers are starting guesses, so adjust them before you start, not after.

## Sources

- [OSM wiki: Automated Edits code of conduct](https://wiki.openstreetmap.org/wiki/Automated_Edits_code_of_conduct)
- [OSM wiki: AI agents](https://wiki.openstreetmap.org/wiki/AI_agents)
- [OSM wiki: Import guidelines](https://wiki.openstreetmap.org/Import/Guidelines)
- [OSMF: Produced Work guideline](https://osmfoundation.org/wiki/Community_Guidelines/Produced_Work_-_Guideline)
- [OSMF: Organised Editing Guidelines](https://osmfoundation.org/wiki/Organised_Editing_Guidelines)
- [OSM help: tracing publicly displayed park maps](https://help.openstreetmap.org/questions/55733/use-of-mapwarper-for-tracing-publically-displayed-maps-for-parks-etc)
- [OSM wiki: Map Warper](https://wiki.openstreetmap.org/wiki/MapWarper) and [Allmaps](https://allmaps.org/)
- [OSM wiki: Fotoshi](https://wiki.openstreetmap.org/wiki/Fotoshi)
- [OSM wiki: Panoramax](https://wiki.openstreetmap.org/wiki/Panoramax) and [Mapillary](https://wiki.openstreetmap.org/wiki/Mapillary)
- [OSM wiki: Every Door](https://wiki.openstreetmap.org/wiki/Every_Door)
- [OSM wiki: StreetComplete](https://wiki.openstreetmap.org/wiki/StreetComplete) and [MapRoulette](https://wiki.openstreetmap.org/wiki/MapRoulette)
- [OSM diary: surveying businesses with a phone camera (May 2026)](https://www.openstreetmap.org/user/JD586/diary/408804)
- [Mapillary blog: Giving AI a sense of place (May 2026)](https://blog.mapillary.com/update/2026/05/21/giving-ai-a-sense-of-place-with-mapillary)
- [Overture Maps: Places guide](https://docs.overturemaps.org/guides/places)
- [Woosmap: Google Places API pricing in 2026](https://www.woosmap.com/blog/google-places-api-pricing)
- [No BS Bitcoin: Stacker News territories](https://nobsbitcoin.com/stacker-news-ships-territories)
- [Paddle pricing](https://paddle.com/pricing)
