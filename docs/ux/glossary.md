# Glossary for translators

Status: `provisional` (copywriter, 2026-11-08). The approved English terms of the web UI, the
emails and the error texts, and the words that stay as they are in every language. Translators
use it with the context of each message (`web/src/locales/context/en.json`) and the voice
(`copy.md`, section 1). The terms come from `ia.md` (one word per concept); this page adds what a
translator needs. Each language adds its own column of approved translations here (Estonian is
the first), or in Weblate's glossary once it runs (design 12.4.1).

## How to use it

- **One term, one translation.** Translate each term the same way on every screen. If a screen
  seems to need another word, ask first: it is probably another concept.
- **"Never" words.** The words in the last column are wrong in the UI, also in translation (do not
  translate "item" as the local word for "object" or "node").
- **Case and inflection.** A term inside a sentence has its own message where English needs
  another case (`role.edit` "Can edit", `role.edit.inline` "can edit"). Inflect freely inside one
  message; never change the case of a placeholder value in code.
- **Tone.** The context file gives each message `playful`, `neutral` or `calm`. Keep the tone, not
  the words: a playful line may use a local idiom; a calm line stays plain and exact.
- **Address.** Informal "you" in every language (Estonian "sina", German "du", French "tu").

## Approved terms

The column "Estonian" holds the approved Estonian translation (`style-guides/et.md`). The words in
parentheses that end in "-" are the stems that every form of the term starts with, or contains
(Estonian inflects and compounds: "kaust", "kausta", "kaustas", "alamkaust"). Where a row has
stems, `web/scripts/check-translations.mjs` checks each message: when the English text uses the
term (or its plural), the Estonian text must contain one of the stems. Alternatives in a cell are
separated by " / " or "; " and pair by position; one Estonian entry stands for all of them.

### Spaces and people

| Term | Meaning | Never | Estonian |
|---|---|---|---|
| space | Where your files live: your **personal space**, or a **team space** you share | tenant, organisation, workspace, account | ruum (ruum-) |
| personal space | The space every person gets at the first sign-in | | isiklik ruum (isikli-) |
| team space | A space for a group of people | | meeskonnaruum (meeskonnaruum-) |
| member | A person in a team space, with a member role | user (in running text) | liige (liige-, liikme-) |
| Owner / Admin / Member / Guest | The member roles of a space (`memberRole.*`) | Viewer, Editor (for member roles) | Omanik (omanik-) / Administraator (administraator-) / Liige (liige-, liikme-) / Külaline (külali-) |
| guest | A person outside the space who sees only what is shared with them | external user | külaline (külali-) |
| invitation, invite | How people join a space | | kutse, kutsuma (kutse-, kutsu-) |
| Space settings | The admin pages of a space | Admin console, preferences | Selle ruumi seaded |
| Sharing rules | The space-wide switches for links, guests and sharing | policy | Jagamise reeglid (reegl-, reegel-) |
| Plan | What the space pays for and its limits | quota, limits (alone), subscription | pakett (paket-) |
| Activity log | The record of events in a space (admins) | audit log, journal | Tegevuslogi (tegevuslogi-) |

### Files

| Term | Meaning | Never | Estonian |
|---|---|---|---|
| item | A file or folder, when the kind does not matter (et: always "fail või kaust", in the plural often "failid ja kaustad"; not "üksus": the person decided 2026-12-05 that "üksus" sounds weird). When the screen knows the kind, the message names it with the `itemKind` select: "3 files" / „3 faili“, "2 folders" / „2 kausta“, and "items" / „fail või kaust“ only for a mix or an unknown kind (card ET-KIND) | node, object, entry, resource; et: üksus | fail või kaust (fail-, kaust-) |
| file / folder | | document (for any file), directory | fail (fail-) / kaust (kaust-) |
| Files | The top of the tree, and the page | root, home, drive | Failid (fail-) |
| tag | A word you attach to items | label, category | silt (silt-, sildi-, silte-) |
| version | One saved state of a file | revision, snapshot, commit | versioon (versioon-) |
| current version | The newest version | head, latest | praegune versioon (praegu-) |
| version name; Name this version | A named version is kept forever | label, pin | versiooni nimi; Anna versioonile nimi |
| Restore | Bring back: a version, or an item from the trash | revert, roll back, undelete, recover | Taasta (taasta-, taaste-) |
| Compare; Compare as | Show the changes between versions | diff | Võrdle, Võrdlusviis (võrdl-, võrrel-) |
| Trash; Move to trash | Where deleted items wait | bin, recycle bin | Prügikast, Vii prügikasti (prügikast-) |
| Delete for good; Empty trash | The only actions that delete. Calm, exact, never playful | purge, delete forever | Kustuta jäädavalt (jäädav-); Tühjenda prügikast (tühjenda-) |
| upload | | transfer | laadi üles, üleslaadimine (laad-) |
| Shared with me | The page of items others shared with you | | Minuga jagatud (minuga jagatud-) |
| View | Open a file to look at it (details panel, share link page). Not the app preview | Preview (for a file) | Vaata |

### Sharing and access

| Term | Meaning | Never | Estonian |
|---|---|---|---|
| access; People with access | What a person or agent may do with an item (a right to do one thing, such as writing, is "õigus") | permission, grant, ACL | ligipääs, Kellel on ligipääs (ligipääs-, õigus-) |
| Give access / Remove access / Change access | | grant, revoke | Anna ligipääs / Eemalda ligipääs / Muuda ligipääsu |
| Can view / Can comment / Can edit / Can manage | The roles on an item (`role.*`) | Viewer, Editor, Owner (on items) | Saab vaadata (vaada-, vaata-) / Saab kommenteerida (kommenteeri-) / Saab muuta (muut-, muud-) / Saab hallata (halla-, haldav-) |
| access level | The four roles on an item as a group, which have an order. Not "role" (English) or "roll" (Estonian): those words are only for member roles and app roles | role (for these four) | ligipääsu tase (tase-, taseme-) |
| share | Give people access to an item | | jagama (jaga-) |
| link; Anyone with the link | A share link | URL token, secret URL | link, Kõik, kellel on link (link-, lingi-, linke-) |
| Turn off (a link, a key, an app password) | Stop it working | revoke, invalidate, disable | Lülita välja (lülit-) |
| Everyone in *Space* | All members of a space | | Kõik ruumis *Space* |
| from folder *Name* | Access that comes from a folder above | inherited | kaustast *Name* |

### Agents

| Term | Meaning | Never | Estonian |
|---|---|---|---|
| agent | An AI or program that works in Ruum for a person | bot, assistant, AI (alone), integration | agent (agent-, agend-) |
| *Agent* for *Person*; *Agent* (agent of *Person*) | The by-line of every agent, one pattern in Estonian (UX review P2) | | *Agent* (kasutaja *Person* agent) |
| app | A program that asks to connect (OAuth consent screen) | client | rakendus (rakendus-) |
| Connect / Allow / Don't allow | The consent actions | authorize | Ühenda (ühend-) / Luba (luba-, lubat-, lubam-) / Ära luba |
| key | An agent key for scripts and the CLI | token, API key (alone) | võti (võti-, võtme-, võtit-) |
| app password | A password for WebDAV clients (Finder, Explorer) | | rakenduse parool (parool-) |
| Pause / Resume | Stop and start an agent | disable, enable | Peata (peata-, peatu-) / Jätka (jätka-) |
| Undo changes | Undo an agent's run of changes | revert, rollback | Võta muudatused tagasi |
| run | Changes an agent made close together | batch, session | tööhoog (one go of work: "ühe hooga tehtud muudatused") |
| Where / Highest access level / Ends on / Changes per hour | The parts of an agent's access | scope, max role, budget | Kus / Kõrgeim ligipääsu tase / Lõpeb / Muudatusi tunnis |
| signed-in device | A session on the Account page | session (as a noun on screen) | sisselogitud seade (seade-, seadme-) |
| sign-in method | Google, Microsoft or a passkey | identity, IdP | sisselogimisviis (sisselogimisvii-) |

### Databases (step 2, `ia.md`)

| Term | Meaning | Never | Estonian |
|---|---|---|---|
| database | A database item in Files | db, instance | andmebaas (andmebaas-) |
| query; Read only / Can change data | | statement, SQL console, write mode | päring (päring-); Ainult lugemiseks / Saab andmeid muuta |
| migration | A change to the tables | schema change (alone), DDL | migratsioon (migratsioon-) |
| branch | A copy of a database to try changes | fork, clone, sandbox | haru (haru-) |
| restore point | A moment you can go back to | snapshot, checkpoint | taastepunkt (taastepunkt-) |
| privacy class: Normal / Personal / Secret | What agents see of a column | data class, sensitivity | privaatsusklass: Tavaline / Isikuandmed / Salajane |
| stand-in | The value agents see instead of personal data | pseudonym, hash, token | asendusväärtus (asendusväärtus-) |
| hidden | A secret value agents never see | masked, redacted | peidetud |
| write access / personal data access | Short-time extra access for agents (et: "kirjutamisõigus", the person's choice of 2026-12-02, not "kirjutusligipääs") | write grant | kirjutamisõigus (kirjutamisõigus-) / isikuandmete ligipääs (isikuandmete ligipääs-) |
| approvals (platform admin) | What a platform admin turned on for a space: public apps, own domains | permits | lubatud võimalused (the person's choice of 2026-12-04; not "load", which clashes with the verb "Luba", nor "kinnitused", which are the one-off approvals of agents' database requests) |
| secret | A named value an app gets at its start; Ruum never shows it. In Estonian name the secret itself, not its value: "Sisesta saladus", "Kustuta saladus", "Saladus puudub" (the person, 2026-12-04); "väärtus" only for the content itself ("saladuse väärtus") | variable, key | saladus (app secrets only; a secret data class stays „salajane“) |
| request; Waiting for you; Approve / Deny | An agent asks a person | ticket | taotlus; Ootab sind; Kinnita / Keeldu |

### Apps and publishing (step 3, design 9.12)

Users never see environments or pipelines (decided by the person, 2026-11-10). These terms apply to the UI,
emails, error texts and examples in them; technical documentation for developers and operators may use the
technical words.

| Term | Meaning | Never | Estonian |
|---|---|---|---|
| draft | The changes being worked on, not visible to the app's users | staging, dev environment | mustand (mustand-) |
| preview | A private, working copy of the app with the draft's changes | staging site, test environment | eelvaade (eelvaade-, eelvaat-) |
| publish | Make the draft live for the app's users | deploy, release, promote, ship | avalda (avalda-) |
| live | What the app's users use now | production, prod, environment | avaldatud (avaldatud-) |
| go back to the previous version | Undo a publish | rollback, revert, redeploy | mine tagasi eelmisele versioonile |

**Simplify, do not rename.** Draft, preview and live hide a whole mechanism (branches, builds, environments,
rollouts) behind three simple ideas, so the technical words stay out there. Where Ruum shows a real technical
object, it uses its real name: a git **branch** is "branch", a commit is "commit", a database **branch** is
"branch". Do not invent new words or hide a thing that already has a good, widely known name.

## One word per concept in Estonian

Card ET-1 (2026-12-02, UX review C10 to C12). The words that were easy to mix up, and the one word
each concept gets. A screen never uses one word for two of these concepts.

| Concept | Estonian | Not | Note |
|---|---|---|---|
| a space (personal or team) | ruum | tööruum, tööala, keskkond | The product name "Ruum" never takes a case ending (`style-guides/et.md`, section 2). |
| the product | Ruum (nominative only) | Ruumi, Ruumis, Ruumiga | Rephrase, say "meie", or write "Ruum-konto". |
| the company or its support speaking | meie, meie tugi | Ruumi meeskond, Ruumi tugi, tugiteenus | English keeps "Ruum's support". |
| the app preview (a private copy of a web app) | eelvaade | | Make one: „Tee uus eelvaade“; open it: „Ava eelvaade“. |
| opening a file to look at it | Vaata | Eelvaade | English "View" (was "Preview" until card ET-1). |
| folder | kaust | kataloog, kollektsioon | The top folder of a space is „ülemine kaust“, the page is „Failid“. |
| agent | agent („see“) | robot, abiline (as a term), „ta“ | „Abiline“ only in playful copy: „Võta endale abiline“. |
| an agent's by-line | {agent} (kasutaja {person} agent) | {agent} kasutajale {person} | One pattern in lists, requests and the agent page. |
| version (of a file, or of a web app) | versioon | redaktsioon, väljalase | A web app's live version is „avaldatud versioon“. |
| publish; live | avalda; avaldatud | juuruta, toodang, otse | A running step: „Avaldatud versiooniks tegemine“. |
| share | jaga, jagamine | levita | |
| app (a web app of a space, or a program that connects) | rakendus | äpp, klient | English uses "app" for both; Estonian follows. Say „veebirakendus“ where the two meet. |
| item (a file or folder) | fail või kaust | üksus, objekt, sõlm | The person 2026-12-05: "üksus" sounds weird. Plural: „3 faili või kausta“; a general plural: „failid ja kaustad“. |
| upload failed | jäi üles laadimata | ootab sind, ebaõnnestus (in upload copy) | „2 faili jäi üles laadimata“. |
| the technical log of a preview | sammude logi (inglise keeles) | | Its lines come from the server in English (backlog ET1-3). |

## Do not translate

Keep these as they are, in every language, also inside sentences:

| Kind | Words |
|---|---|
| Product name | **Ruum** (the name, always with a capital letter; the Estonian word for a space is "ruum" in lower case: see `style-guides/et.md`, section 2) |
| Other products | Google, Microsoft, Claude, Claude Desktop, Claude Code, ChatGPT, Finder, Explorer, Firefox, Safari, Chrome, macOS, Windows, iPhone |
| Protocols and formats | MCP, OAuth, WebDAV, CLI, API, JSON, XML, CSV, PDF, HTML, Markdown, SQL, UUID |
| Database names and words | Postgres, SQLite, SQL keywords (SELECT, WHERE, LIMIT, CREATE TABLE), extension names (postgis, vector, pg_trgm, ...) |
| Typed text | Commands and what people type: `/mcp`, `ruum`, server addresses |
| Codes | Error codes (`not_found`), request IDs, key prefixes (`ruum_agent_...`) |
| Placeholders | Every `{name}` in a message, and tags such as `<b>`, `<link>`, `<button>`: keep them, move them where the grammar needs them |
| Plan names | Free, Personal, Team, Business: keep unless marketing gives a local name |

Translate the names of other products' screens and buttons (ChatGPT's "Settings", Claude's
"Connectors") with the words those products show in your language, not literally.

## Style per language

Each language has a style guide (formality, punctuation, numbers and dates, gender-neutral
wording) in `style-guides/<tag>.md`. Estonian: `style-guides/et.md`.
