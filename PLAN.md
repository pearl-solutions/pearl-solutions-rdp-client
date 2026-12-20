# PLAN.md — Pearl Solutions Remote Client

> Plan technique de référence pour un client desktop multi-protocoles, développé en Rust et GPUI.
>
> Objectif : gérer plusieurs connexions RDP et SSH simultanément, conserver les sessions actives lors du changement d'onglet, fournir un logiciel rapide, sécurisé, stable, simple à installer et maintenable.
>
> Statut : document de conception initial. Les versions exactes des dépendances seront figées dans `Cargo.lock` après validation d'un prototype de compatibilité.

---

## Implementation status (2026-12-20)

The V1 scope below is implemented in the workspace described in `README.md`
and `docs/ARCHITECTURE.md`, and has grown beyond it by owner decisions.
Decisions taken during implementation are recorded in `docs/decisions/`
(ADR 0001–0027 at the time of writing; the index in
`docs/decisions/README.md` is the reference for later ones). End-user
documentation is in `docs/USER_GUIDE.md`. Released versions: 1.0.0 to
1.10.0 (tags `v*`); the items marked "after 1.10.0" are in `main` or the
working tree and not released yet. Summary:

- **Done and tested (Linux x86_64):** domain model and session state machine,
  Session Manager (one supervisor per session, bounded queues, explicit
  disconnect/reconnect/close), SQLite storage with versioned migrations, OS
  credential store abstraction, SSH engine (host-key trust decisions, password
  and key auth, PTY shell), terminal (alacritty_terminal), SFTP browse/transfer,
  RDP engine (FreeRDP 3 on a dedicated thread, NLA/TLS, certificate trust,
  frames, input), import/export, window/tab model with background sessions and
  multiple windows, GPUI interface.
- **Connection types today:**
  - RDP (FreeRDP 3): dynamic resolution (ADR 0011); graphics pipeline,
    audio playback, text clipboard and file copy-paste per profile
    (ADR 0012, 0013), on for new profiles and off for imported ones since
    ADR 0017; remote mouse cursor (ADR 0019); RD Gateway per profile
    (ADR 0024). Devices, drives, printers, smart cards, ports and the
    microphone are never redirected.
  - SSH: password, private key and SSH agent (ADR 0020), strict host keys.
  - SFTP side panel of SSH terminals, and a two-pane file explorer as its
    own `Files` session for SFTP and FTP (ADR 0021).
  - FTP/FTPS (ADR 0022): FTPS by default, plain FTP behind a warning. FTP
    is no longer out of the initial scope (§1.2) by owner decision.
  - Local terminal (ADR 0025): default, detected or custom shell, WSL;
    command execution allowed for this feature by owner decision.
- **Product rename (ADR 0016):** Remote Manager became Pearl Solutions Remote
  Client (binary `pearl-solutions-remote-client`, crates `pearl-*`); data
  directories, saved passwords and profile exports of the former name are
  migrated automatically.
- **Organisation:** saved workspaces (ADR 0014, schema v2) with ordered
  opening and a capacity check before a partial opening (1.9.0); groups
  with a server picker to connect a whole group; cross-window session
  dashboard and in-app alerts with manual retry (no automatic
  reconnection, ADR 0008); recent connections and a `Ctrl+K` launcher;
  favorites, colors and notes kept on this device (ADR 0027, schema v5);
  bulk editing in one transaction (ADR 0027).
- **Import/export:** archive encrypted with a password (ADR 0023; saved
  passwords only when ticked); bounded preview and insert-only import of
  `.rdp` and CSV files (ADR 0026).
- **Terminal and tabs after 1.10.0:** right-click menu, word and line
  selection, scrollback search, confirmation of multi-line pastes,
  `http`/`https` links (text and OSC 8), `Cmd` shortcuts on macOS, a second
  session to the same connection, tab shortcuts (close, go to tab,
  reconnect), shell picker on the local terminal button, and a true full
  screen for remote desktops.
- **Updates (ADR 0018):** check of GitHub Releases at startup (can be
  turned off) and from **About**; one-click install after a SHA-256 check;
  since 1.8.0 the update card shows the notes of every skipped version,
  generated from Conventional Commits (`scripts/release-notes.sh`).
  `SHA256SUMS.txt` is not signed yet.
- **Packages and release pipeline (ADR 0015):** every `v*` tag since
  v1.0.0 has built portable archives for Windows x64 (FreeRDP DLLs
  included), macOS on Apple Silicon (Homebrew FreeRDP needed) and Linux
  x86_64 (distribution FreeRDP 3) and drafted a GitHub release; the
  maintainer publishes by hand. No installer, code signing or
  notarization (§12).
- **ARM64 (after 1.10.0, unverified):** the `Package` workflow also builds
  Windows aarch64 and Linux aarch64 archives on native ARM runners, and the
  updater picks the archive of the running architecture. These jobs have
  not run on GitHub yet and no archive has been tried on a device
  (`docs/BUILDING.md`, "ARM64 builds"). §2 planned ARM64 only after the
  first stable versions.
- **Languages (in progress):** 1.10.0 is English only. English, French,
  Spanish and German are being added: the interface follows the system
  language, and a Language setting in the application overrides it.
  Not released and not verified yet.
- **Session lifetime:** supervised RDP attempts keep their slot through
  native thread exit, including after an async stop timeout (ADR 0003).
  See `docs/BUILDING.md` for the opt-in frame and native RDP soak tests.
- **Phase gates:** session survival across tab switch/move/detach/window close
  is covered by `application::workspace` tests; SSH integration tests run
  against an in-process server; RDP end-to-end tests run against a local
  FreeRDP shadow server (`scripts/rdp-shadow-test.sh`).
- **Not done / not verified:** systematic tests on real Windows servers (the
  owner reports RDP connection and text clipboard working); GFX, audio, file
  copy-paste, the remote cursor and dynamic resolution against a real
  server; RD Gateway against a real gateway; FTP/FTPS against real servers;
  Pageant and the Windows OpenSSH agent pipe; local terminals on Windows
  (ConPTY) and WSL; on-screen rendering on a physical Linux display; ARM64
  builds; Intel Macs; installers, signing and notarization (§12); signed
  update checksums; RDP process isolation (ADR 0003, still open); jump
  hosts and tunnels (phase 6); performance benchmarks on reference
  machines (§7.3; only the frame and shadow soak measurements exist).

---

## 1. Vision et objectifs

Construire une application native qui permet de :

- enregistrer et organiser des connexions distantes ;
- ouvrir plusieurs sessions RDP et SSH en parallèle ;
- passer d'une session à l'autre sans fermer ni recréer la connexion ;
- gérer proprement les déconnexions, reconnexions et erreurs ;
- stocker les paramètres et protéger les secrets ;
- proposer des transferts SFTP et des fonctionnalités réseau avancées dans des modules séparés ;
- être installable sans imposer à l'utilisateur une chaîne de compilation ou des dépendances de développement.

### 1.1 Objectifs non négociables

1. **Persistance des sessions :** masquer ou quitter un onglet ne ferme pas la connexion.
2. **Isolation :** une session défaillante ne doit pas faire tomber l'application ni les autres sessions.
3. **Sécurité par défaut :** aucune validation automatique de certificat ou de clé hôte inconnue.
4. **Réactivité :** aucun appel réseau, disque ou décodage coûteux sur le thread UI.
5. **Ressources maîtrisées :** limites configurables et comportement explicite en cas de surcharge.
6. **Installation simple :** paquets natifs signés lorsque possible, dépendances runtime embarquées ou documentées.
7. **Maintenance :** interfaces internes documentées, tests automatisés, versions verrouillées et mises à jour reproductibles.

### 1.2 Hors périmètre initial

- serveur central de gestion de parc ;
- synchronisation cloud des identifiants ;
- exécution de commandes à distance sans action explicite ;
- prise de contrôle furtive ;
- VNC, Telnet et protocoles propriétaires non spécifiés (FTP/FTPS a été ajouté depuis, ADR 0022) ;
- enregistrement vidéo des sessions ;
- gestion multi-utilisateur ou collaboration en temps réel.

Ces éléments pourront être étudiés après stabilisation du socle.

---

## 2. Plateformes et périmètre fonctionnel

### Cibles de livraison

- **Windows 10/11 x64 :** cible prioritaire, notamment pour RDP.
- **Linux x86_64 :** cible secondaire ; formats AppImage et/ou DEB/RPM selon les validations.
- **macOS :** cible ultérieure, après validation du backend GPUI, de FreeRDP et du packaging natif.

La prise en charge ARM64 sera évaluée après les premières versions stables.

> Note (2026-12-20): macOS on Apple Silicon ships with every release since
> 1.0.0, next to Windows x64 and Linux x86_64 (portable archives, ADR 0010
> note, ADR 0015). Windows aarch64 and Linux aarch64 archives were added to
> the release workflow after 1.10.0 and are not verified yet.

### Protocoles

| Fonction | V1 | Évolution |
|---|---:|---:|
| RDP vers Windows | Oui | Audio, redirection avancée |
| SSH interactif | Oui | Multiplexage et bastions |
| Authentification SSH par clé | Oui | Agent SSH |
| Authentification SSH par mot de passe | Oui | — |
| SFTP | Oui, si le socle est stable | File manager avancé |
| Tunnel SSH local | Non | Oui |
| Tunnel SSH distant/dynamique | Non | Après audit |
| Import/export de profils | Oui | Formats supplémentaires |
| RDP via gateway/RD Gateway | À valider | Oui |
| RDP NLA/CredSSP | Obligatoire à valider | — |
| Presse-papiers RDP | Oui, si supporté proprement | Politiques de redirection |
| Transfert de fichiers RDP | Pas garanti en V1 | Selon FreeRDP |

Ne pas annoncer une fonctionnalité comme disponible avant d'avoir validé son comportement sur les systèmes cibles.

---

## 3. Stack technique retenue

### 3.1 Langage et application

| Domaine | Technologie | Rôle |
|---|---|---|
| Langage | Rust stable | Code principal |
| Interface native | GPUI | Fenêtres, composants, rendu |
| Runtime asynchrone | Tokio | I/O réseau, tâches et timers |
| Sérialisation | Serde | Modèles et configuration |
| Identifiants | UUID v4 ou v7 | Identité stable des profils et sessions |
| Dates | `time` ou `chrono` | Horodatage ; choisir une seule bibliothèque |
| Erreurs | `thiserror` + `anyhow` | Erreurs typées et propagation |
| Tracing | `tracing` + `tracing-subscriber` | Logs structurés et diagnostics |
| Configuration | TOML + Serde | Préférences non sensibles |
| Base locale | SQLite via `rusqlite` ou `sqlx` | Profils, groupes, métadonnées |
| Migrations | migrations SQL versionnées | Évolution du schéma |
| Tests asynchrones | Tokio test | Tests de concurrence et réseau |

**Décision :** GPUI est la couche de présentation. Tokio et les moteurs protocolaires ne doivent pas dépendre du cycle de rendu GPUI.

### 3.2 SSH

- `russh` : client SSH asynchrone en Rust.
- `russh-sftp` : SFTP, après vérification de compatibilité avec la version de `russh`.
- `zeroize` : effacement au mieux des buffers contenant des secrets.
- `ssh-key` : parsing et manipulation des clés si nécessaire.
- `known_hosts` : implémentation applicative persistante et auditée, ou bibliothèque dédiée vérifiée.
- Agent SSH : intégration native à étudier par plateforme ; ne pas réimplémenter un agent sans besoin précis.

Exigences :

- validation de la clé hôte selon `known_hosts` ;
- premier contact soumis à confirmation explicite ;
- alerte bloquante en cas de changement de clé ;
- algorithmes modernes activés par défaut ;
- algorithmes obsolètes désactivés, avec éventuelle option de compatibilité explicite ;
- authentification par clé, mot de passe et agent selon les plateformes ;
- aucune écriture des mots de passe dans les logs ;
- timeouts de connexion, d'authentification et d'inactivité configurables.

### 3.3 RDP

**Moteur retenu : FreeRDP**, intégré au code Rust via une couche FFI dédiée.

Raisons :

- implémentation RDP mature ;
- prise en charge des mécanismes complexes du protocole ;
- évite de réimplémenter RDP ;
- compatibilité plus réaliste avec les serveurs Windows existants.

À valider avant de figer l'architecture :

- version de FreeRDP retenue et licence exacte ;
- API publique stable utilisable depuis FFI ;
- compilation et distribution sur chaque OS ;
- NLA/CredSSP et TLS ;
- gestion du thread de boucle FreeRDP ;
- callbacks et remontée des événements ;
- rendu des frames vers GPUI ;
- clavier, souris, redimensionnement et presse-papiers ;
- comportement lors de la fermeture et de la reconnexion ;
- éventuelle dépendance à des bibliothèques système.

**Ne pas appeler directement l'API C FreeRDP depuis les composants GPUI.** Créer un crate `rdp-ffi` contenant les déclarations FFI minimales, puis un crate `rdp-engine` avec une API Rust sûre.

Le moteur RDP doit tourner dans un thread dédié ou un processus worker isolé si les contraintes de FreeRDP, de stabilité ou de sécurité l'imposent. Le choix thread/processus sera arrêté après un prototype et des tests de crash, de mémoire et de rendu.

### 3.4 Rendu RDP

Le rendu doit éviter les copies de pixels inutiles.

Pipeline cible :

1. FreeRDP reçoit et décode les mises à jour graphiques.
2. Le callback du moteur signale une région modifiée ou une frame.
3. Les buffers sont transférés avec une propriété mémoire claire.
4. La couche de présentation met à jour la surface visible.
5. Les frames d'une session masquée sont limitées ou regroupées selon les capacités du backend, sans déconnecter la session.

Étudier le chemin GPU/texture supporté par GPUI et les formats de pixels de FreeRDP. Prévoir une voie CPU de secours pour les plateformes où le partage GPU n'est pas fiable.

Ne jamais bloquer le thread UI pendant le décodage ou la conversion d'image.

### 3.5 Terminal SSH

Le terminal doit être séparé du transport SSH.

Options à évaluer :

- `alacritty_terminal` pour le moteur de terminal et l'état du buffer ;
- un parseur VT éprouvé si le moteur précédent n'est pas adapté ;
- GPUI pour afficher les cellules, gérer la sélection et les entrées.

Le moteur doit prendre en charge au minimum :

- UTF-8 ;
- séquences ANSI/VT courantes ;
- couleurs 16/256/RGB ;
- redimensionnement PTY ;
- historique configurable ;
- copier/coller ;
- touches spéciales et raccourcis ;
- rendu correct des caractères larges et combinaisons Unicode.

Ne pas développer un parseur ANSI maison.

### 3.6 Stockage et secrets

- SQLite pour les profils, groupes, préférences liées aux connexions et métadonnées.
- TOML pour la configuration globale non sensible, si utile.
- **Credential Manager Windows**, **Keychain macOS**, **Secret Service/libsecret Linux** pour les secrets.
- `keyring` peut être évalué comme abstraction multiplateforme, après vérification des backends et des comportements réels.
- `zeroize` pour les buffers secrets contrôlables.
- Ne pas considérer SQLCipher comme nécessaire si aucun secret n'est stocké dans SQLite. Si un chiffrement de base est requis, choisir une implémentation maintenue et tester son packaging.

Les bases locales ne contiennent jamais de mot de passe en clair, de clé privée en clair ou de jeton d'authentification.

### 3.7 Réseau et sécurité système

- `tokio` pour le réseau asynchrone ;
- `socket2` seulement si un besoin réseau précis le justifie ;
- TLS/RDP confié à FreeRDP et sa configuration validée ;
- validation stricte des certificats ;
- résolution DNS et connexions soumises à des timeouts ;
- limites de taille des buffers et des files d'événements ;
- pas de serveur réseau local ouvert par défaut.

### 3.8 Qualité et outillage

- `cargo fmt` : formatage ;
- `clippy` : lint ;
- `cargo nextest` : exécution des tests ;
- `cargo deny` : licences, advisories et dépendances interdites ;
- `cargo audit` : vulnérabilités connues ;
- `cargo llvm-cov` : couverture ;
- `criterion` : benchmarks ciblés ;
- `proptest` : tests de propriétés pour parseurs et états ;
- `insta` : tests de snapshots lorsque pertinents ;
- GitHub Actions : CI multi-plateforme ;
- Dependabot ou Renovate : mises à jour contrôlées.

Éviter d'ajouter des crates pour des fonctions triviales. Chaque dépendance doit avoir un propriétaire, une raison et une politique de mise à jour.

---

## 4. Architecture logicielle

### 4.1 Principes

- Architecture en couches et crates orientés responsabilités.
- Le domaine ne dépend ni de GPUI ni de FreeRDP.
- Le Session Manager possède le cycle de vie des sessions.
- Les moteurs protocolaires possèdent les sockets et ressources de protocole.
- Les vues sont des consommateurs d'événements, pas les propriétaires des connexions.
- Les commandes UI sont envoyées via des canaux typés.
- Les événements sont transmis vers l'UI sans accès concurrent non contrôlé à l'état interne.

### 4.2 Diagramme

```text
Application
├── GPUI / Presentation
│   ├── Window Manager
│   ├── Tab Manager
│   ├── Session Views
│   └── Command Dispatcher
│
├── Application Services
│   ├── Connection Service
│   ├── Session Manager
│   ├── Credential Service
│   └── Import / Export Service
│
├── Domain
│   ├── Connection Profile
│   ├── Session
│   ├── Protocol
│   ├── Session State
│   └── Policies
│
├── Protocol Engines
│   ├── SSH Engine (russh)
│   ├── SFTP Engine
│   └── RDP Engine (FreeRDP FFI)
│
├── Infrastructure
│   ├── SQLite Repository
│   ├── OS Keychain
│   ├── Logging
│   └── Platform Services
│
└── Runtime
    ├── Tokio
    ├── Worker Threads
    └── Event Channels
```

### 4.3 Workspace Cargo envisagé

```text
pearl-solutions-remote-client/
├── Cargo.toml
├── Cargo.lock
├── rust-toolchain.toml
├── rustfmt.toml
├── clippy.toml
├── PLAN.md
├── README.md
├── LICENSES/
├── docs/
│   ├── ARCHITECTURE.md
│   ├── SECURITY.md
│   ├── THREAT_MODEL.md
│   ├── BUILDING.md
│   ├── PACKAGING.md
│   └── decisions/
├── crates/
│   ├── app/
│   ├── ui/
│   ├── domain/
│   ├── application/
│   ├── session-manager/
│   ├── protocol-api/
│   ├── ssh-engine/
│   ├── sftp-engine/
│   ├── rdp-ffi/
│   ├── rdp-engine/
│   ├── terminal-engine/
│   ├── storage/
│   ├── credentials/
│   ├── platform/
│   └── telemetry/
├── assets/
├── packaging/
│   ├── windows/
│   ├── linux/
│   └── macos/
├── tests/
│   ├── integration/
│   ├── fixtures/
│   └── performance/
└── .github/
    └── workflows/
```

> Note (2026-12-20): the implemented workspace has no `telemetry` crate
> (no telemetry is sent) and adds `ftp-engine` (ADR 0022), `local-engine`
> (ADR 0025) and `updater` (ADR 0018); `platform` holds clipboard file
> lists and the Windows remote cursor (ADR 0013, 0019). The current list is
> in `README.md` ("Repository layout") and `docs/ARCHITECTURE.md`.

Les crates peuvent être fusionnés si le découpage devient artificiel. Garder les frontières de sécurité et de responsabilité, pas une multiplication inutile de petits packages.

### 4.4 Responsabilités

| Crate | Responsabilité |
|---|---|
| `app` | Point d'entrée, bootstrap et assemblage |
| `ui` | GPUI, fenêtres, onglets, vues |
| `domain` | Types métier et règles indépendantes |
| `application` | Cas d'utilisation et orchestration |
| `session-manager` | Création, état, fermeture et supervision |
| `protocol-api` | Traits et messages communs aux moteurs |
| `ssh-engine` | Transport et sessions SSH |
| `sftp-engine` | Transferts SFTP |
| `rdp-ffi` | FFI FreeRDP minimale et sûre autant que possible |
| `rdp-engine` | Cycle de vie RDP, événements et rendu |
| `terminal-engine` | État du terminal et interprétation VT |
| `storage` | SQLite et migrations |
| `credentials` | Accès au coffre-fort du système |
| `platform` | Fonctions spécifiques à chaque OS |
| `telemetry` | Logs, diagnostics et métriques locales |

---

## 5. Modèle de session et gestion des onglets

### 5.1 Règle fondamentale

**Un onglet est une représentation d'une session, pas la session elle-même.**

Le Tab Manager conserve des références par identifiant de session. Le Session Manager conserve les moteurs et leur état tant qu'une session est active ou explicitement conservée.

Fermer une vue ne doit pas détruire implicitement la connexion. L'action « fermer la session » doit être distincte de « changer d'onglet » ou « fermer la fenêtre ».

### 5.2 Cycle de vie

```text
Created
  |
  v
Resolving
  |
  v
Connecting
  |
  v
Authenticating
  |
  v
Connected <-------------------+
  |                           |
  | transport lost            | reconnect success
  v                           |
Disconnected -> Reconnecting -+
  |
  v
Closing
  |
  v
Closed

Tout état peut aboutir à Failed avec une erreur typée.
```

Définir précisément les transitions permises et les effets associés. Une seule tâche doit être propriétaire du changement d'état d'une session.

### 5.3 État de session

Modèle indicatif :

```rust
struct SessionId(Uuid);

enum Protocol {
    Rdp,
    Ssh,
}

enum SessionStatus {
    Created,
    Resolving,
    Connecting,
    Authenticating,
    Connected,
    Disconnected,
    Reconnecting,
    Closing,
    Closed,
    Failed(SessionError),
}

struct SessionSnapshot {
    id: SessionId,
    profile_id: Uuid,
    protocol: Protocol,
    status: SessionStatus,
    started_at: Option<OffsetDateTime>,
    last_activity: Option<OffsetDateTime>,
}
```

Les snapshots exposés à l'UI ne doivent contenir aucun secret, socket ou handle natif.

### 5.4 Gestion des fenêtres

- Chaque fenêtre possède une collection d'onglets.
- Un onglet référence un `SessionId` et possède son état de présentation.
- Plusieurs fenêtres peuvent afficher des sessions différentes.
- Déplacer un onglet entre fenêtres transfère uniquement la vue et sa référence.
- Fermer une fenêtre demande une décision explicite pour les sessions qu'elle affiche.
- Les sessions peuvent rester actives sans vue, dans la limite des politiques de ressources.
- La fermeture de l'application déclenche une procédure de shutdown contrôlée, avec option de confirmation si des sessions sont actives.

### 5.5 Politique des sessions en arrière-plan

- SSH : conserver le canal connecté ; ne pas suspendre les lectures réseau.
- RDP : conserver la connexion et les traitements protocolaires ; limiter uniquement le travail de rendu non visible lorsque c'est sûr.
- Ne jamais arrêter la boucle réseau uniquement parce que l'onglet est masqué.
- Ne pas supposer que le serveur maintiendra une session indéfiniment : gérer keepalive, timeouts et déconnexions selon le protocole.
- En cas de dépassement mémoire ou de nombre maximal de sessions, informer l'utilisateur et appliquer une politique explicite ; ne jamais fermer arbitrairement une session active.

---

## 6. API interne des moteurs

Créer un contrat commun sans forcer RDP et SSH à partager des abstractions qui n'ont pas de sens.

Exemple indicatif :

```rust
trait ProtocolEngine: Send + Sync {
    fn protocol(&self) -> Protocol;
    async fn connect(&self, request: ConnectRequest) -> Result<EngineHandle>;
    async fn close(&self, handle: EngineHandle) -> Result<()>;
}
```

En pratique, préférer des traits spécifiques (`SshEngine`, `RdpEngine`) derrière une façade de session, car les opérations de terminal et de rendu RDP sont différentes.

### Commandes UI → application

- `CreateSession`
- `ConnectSession`
- `DisconnectSession`
- `ReconnectSession`
- `CloseSession`
- `SendTerminalInput`
- `ResizeTerminal`
- `SendRdpInput`
- `ResizeRdp`
- `TransferFile`
- `UpdateSessionPreferences`

### Événements application → UI

- `SessionStateChanged`
- `ConnectionProgress`
- `TerminalOutput`
- `TerminalTitleChanged`
- `RdpFrameAvailable`
- `ClipboardUpdate`
- `TransferProgress`
- `TransferCompleted`
- `SessionError`
- `SessionClosed`

Les événements de sortie volumineux, notamment terminal et frames RDP, doivent utiliser des files bornées et une stratégie de backpressure. Ne pas accumuler indéfiniment des frames si l'UI est lente.

---

## 7. Performance et consommation

### 7.1 Règles d'implémentation

- Aucun I/O réseau sur le thread GPUI.
- Aucun accès SQLite synchrone bloquant le thread UI.
- Aucun décodage RDP lourd sur le thread UI.
- Files de messages bornées.
- Buffers réutilisables lorsque pertinent.
- Limiter la fréquence des mises à jour UI.
- Éviter les clones de gros buffers.
- Utiliser `Bytes` ou des buffers partagés uniquement quand cela simplifie réellement la propriété mémoire.
- Annuler proprement les tâches lors de la fermeture d'une session.
- Éviter le polling rapide ; privilégier événements et timers raisonnables.
- Mesurer avant d'optimiser.

### 7.2 Gestion des ressources

Définir des limites configurables :

- nombre maximal de sessions simultanées ;
- taille maximale des files de sortie ;
- mémoire maximale du scrollback par terminal ;
- taille des transferts SFTP en mémoire ;
- nombre de transferts simultanés ;
- fréquence de rendu des sessions non visibles ;
- délais de connexion et d'authentification.

Les valeurs par défaut seront déterminées par les benchmarks sur les machines de référence, et non choisies arbitrairement.

### 7.3 Objectifs de performance à vérifier

Ce sont des objectifs de validation, pas des garanties avant mesure :

- changement d'onglet sans reconnexion ni attente réseau ;
- interface utilisable pendant une connexion lente ou bloquée ;
- absence de croissance mémoire continue lors d'une session SSH longue ;
- files d'événements bornées ;
- aucune perte d'événement d'état critique ;
- fermeture d'une session sans blocage global ;
- rendu RDP fluide sur matériel de référence, avec mesure du temps de frame et de la charge CPU/GPU.

Créer des benchmarks reproductibles avec versions de FreeRDP, OS, résolution, débit et nombre de sessions consignés.

---

## 8. Sécurité — exigences obligatoires

### 8.1 Modèle de menace

Protéger contre :

- vol du fichier de configuration ou de la base ;
- exposition accidentelle de secrets dans les logs ou les crash reports ;
- serveur SSH usurpé ou clé hôte modifiée ;
- certificat RDP invalide ou serveur usurpé ;
- injection de données terminal malformées ;
- fichiers SFTP dangereux ou chemins mal interprétés ;
- dépendance compromise ou vulnérable ;
- corruption mémoire ou crash dans le code FFI ;
- ouverture accidentelle de tunnels ou redirections ;
- export non protégé de profils contenant des informations sensibles.

Ne pas prétendre protéger contre un poste déjà compromis ou un administrateur local malveillant.

### 8.2 Gestion des identifiants

- Utiliser le coffre-fort natif de l'OS.
- Ne jamais stocker de mot de passe en clair dans SQLite, TOML ou JSON.
- Ne jamais écrire les secrets dans les logs, messages d'erreur ou traces.
- Ne pas inclure les secrets dans les exports par défaut.
- Demander une confirmation avant d'exporter des paramètres sensibles.
- Utiliser des buffers secrets et les effacer au mieux après usage.
- Limiter la durée de vie des copies en mémoire.
- Ne pas afficher un secret après sa saisie.
- Ne pas créer de mécanisme de synchronisation cloud des secrets en V1.

### 8.3 SSH

- Vérification stricte de `known_hosts`.
- Confirmation explicite du fingerprint lors d'un premier contact.
- Blocage par défaut si une clé connue change.
- Algorithmes modernes par défaut.
- Désactivation des algorithmes faibles.
- Pas de fallback silencieux vers une sécurité plus faible.
- Vérification des permissions des fichiers de clés si l'application les lit directement.
- Pas de commande distante automatique au moment de la connexion.

### 8.4 RDP

- TLS/NLA activés selon les capacités du serveur et les exigences de sécurité.
- Validation des certificats ; aucun mode « accepter tous les certificats » par défaut.
- Afficher clairement les erreurs de certificat et les exceptions explicitement autorisées.
- Pas de stockage d'identifiants RDP hors coffre-fort système.
- Redirections de périphériques et lecteurs désactivées ; presse-papiers et audio visibles et désactivables par profil, activés pour les nouveaux profils (ADR 0017).
- Vérifier les options de sécurité et les comportements par version de FreeRDP.

### 8.5 FFI et isolation

FreeRDP étant du code natif :

- réduire la surface FFI ;
- vérifier les pointeurs, tailles et durées de vie ;
- encapsuler les ressources natives dans des types RAII ;
- interdire les callbacks vers des objets Rust détruits ;
- documenter les règles de thread-safety ;
- tester les scénarios d'arrêt pendant un callback ;
- envisager un processus worker séparé pour isoler les crashs et renforcer la frontière de sécurité.

Un processus séparé ajoute de la complexité IPC et de packaging. Le choix doit être documenté après prototype, avec une préférence pour l'isolation si la stabilité du binding ne peut pas être démontrée.

### 8.6 Logs et diagnostics

- Logs locaux structurés.
- Niveaux configurables.
- Masquage systématique des identifiants, mots de passe, clés et tokens.
- Pas de capture du contenu terminal par défaut.
- Pas de télémétrie distante par défaut.
- Rapport de diagnostic exportable après aperçu et confirmation.
- Rotation et taille maximale des logs.

### 8.7 Supply chain

- `Cargo.lock` versionné pour l'application.
- Audit régulier des advisories.
- Revue des licences des crates et de FreeRDP.
- Sources de build identifiées.
- Versions et sommes de contrôle des dépendances natives.
- Builds reproductibles autant que possible.
- Signature des binaires et installateurs.
- SBOM à chaque release stable.
- Processus de réponse aux vulnérabilités.

---

## 9. Stockage et format des profils

### 9.1 Modèle de données

Tables SQLite proposées :

- `connection_profiles`
- `connection_groups`
- `profile_tags`
- `known_hosts`
- `app_settings`
- `schema_migrations`

Les secrets restent dans le coffre-fort système. SQLite conserve uniquement une référence opaque au secret.

### 9.2 Profil de connexion

Champs possibles :

```text
id
name
protocol
hostname
port
username
group_id
created_at
updated_at
last_connected_at
connection_options
credential_reference
```

`connection_options` est une structure typée versionnée, pas un blob arbitraire non validé.

### 9.3 Import / export

- Format JSON versionné ou archive documentée.
- Validation stricte des champs.
- Taille maximale d'import.
- Aucun secret inclus par défaut.
- Avertissement avant import de profils inconnus.
- Prévention des chemins arbitraires si une archive est utilisée.
- Tests de migration entre versions de format.

---

## 10. Organisation des fenêtres et de l'état de présentation

Aucune décision de design visuel n'est imposée ici.

### Concepts fonctionnels

- **Fenêtre principale :** conteneur de travail.
- **Onglet :** vue associée à un `SessionId`.
- **Vue de session :** rendu RDP ou terminal SSH.
- **Gestionnaire de fenêtres :** maintient la relation entre fenêtres, onglets et sessions.
- **Session Manager :** indépendant des fenêtres et de GPUI.

### Règles

1. Un `SessionId` est stable pendant toute la durée de vie de la connexion.
2. Un onglet ne possède jamais le socket ou le moteur.
3. Un onglet peut être déplacé entre fenêtres.
4. Plusieurs vues ne peuvent pas contrôler simultanément le même flux d'entrée sans arbitrage explicite.
5. Une session sans onglet reste dans le Session Manager si elle est conservée.
6. Une fermeture d'onglet propose une action non ambiguë : détacher la vue ou terminer la session.
7. Les fenêtres restaurées au démarrage ne reconnectent pas automatiquement sans politique et consentement définis.
8. Le redémarrage de l'application ne peut pas restaurer une session TCP morte ; il peut seulement restaurer les profils et proposer une reconnexion.

---

## 11. Expérience d'utilisation fonctionnelle

Sans définir l'apparence de l'interface, le parcours doit rester direct :

1. Créer un profil RDP ou SSH.
2. Enregistrer les paramètres non sensibles.
3. Choisir le mode d'authentification.
4. Tester ou ouvrir la connexion.
5. Voir l'état réel de la session.
6. Ouvrir d'autres sessions sans attendre la fermeture de la précédente.
7. Changer de session instantanément côté interface.
8. Fermer explicitement une session ou la conserver en arrière-plan.
9. Reconnecter une session perdue sans affecter les autres.

Prévoir des erreurs actionnables : DNS, refus de connexion, timeout, authentification, host key, certificat, protocole incompatible, serveur indisponible.

---

## 12. Installation, build et distribution

### 12.1 Principes

- L'utilisateur final ne doit pas installer Rust, Cargo, CMake ou les outils de compilation.
- Embarquer les bibliothèques natives requises lorsque leurs licences et conditions de distribution le permettent.
- Détecter les prérequis manquants et afficher une erreur exploitable.
- Fournir un désinstalleur propre.
- Ne jamais supprimer les profils ou secrets lors d'une mise à jour ou désinstallation sans consentement clair.
- Séparer données utilisateur, cache, logs et fichiers de programme.

### 12.2 Windows

- Build x64 MSVC.
- Toolchain C/C++ et CMake pour compiler FreeRDP si nécessaire.
- Installateur MSI ou EXE signé.
- Bibliothèques runtime embarquées ou prérequis clairement gérés.
- Signature Authenticode.
- Mise à jour avec vérification de signature.
- Test sur machine Windows propre sans environnement de développement.

### 12.3 Linux

- Définir les distributions et versions officiellement supportées.
- Construire et tester DEB/RPM selon la demande.
- AppImage seulement si les dépendances natives et GPUI sont compatibles.
- Gérer correctement les dépendances système de GTK/Wayland/X11 selon GPUI.
- Tester sur session Wayland et X11 si prises en charge.
- Documenter les permissions du coffre-fort Secret Service.
- Signer les dépôts et paquets lorsque possible.

### 12.4 macOS

- Bundle `.app`.
- Signature Developer ID.
- Notarisation Apple.
- Intégration Keychain.
- Vérification des permissions et dépendances natives.
- Support annoncé uniquement après tests sur les versions macOS retenues.

### 12.5 Mises à jour

- Canal stable et canal de test éventuellement.
- Vérification cryptographique des manifests et binaires.
- Installation atomique ou rollback.
- Pas de migration destructive des profils.
- Notes de version et provenance des builds.

---

## 13. Tests et critères d'acceptation

### 13.1 Tests unitaires

- transitions d'état ;
- règles de fermeture ;
- validation des profils ;
- migrations SQLite ;
- parsing et validation des imports ;
- politiques de reconnexion ;
- masquage des secrets ;
- limites de buffers et files.

### 13.2 Tests d'intégration SSH

Utiliser des conteneurs ou environnements de test contrôlés :

- authentification par clé ;
- authentification par mot de passe ;
- clé hôte inconnue ;
- clé hôte modifiée ;
- serveur inaccessible ;
- coupure réseau ;
- session longue ;
- sortie terminal importante ;
- redimensionnement PTY ;
- SFTP upload/download ;
- chemins invalides et permissions insuffisantes.

### 13.3 Tests d'intégration RDP

Environnements Windows de test :

- connexion avec NLA ;
- certificats valides et invalides ;
- authentification échouée ;
- résolution et redimensionnement ;
- clavier et souris ;
- presse-papiers selon les politiques ;
- perte réseau ;
- fermeture pendant un callback ;
- reconnexion ;
- plusieurs sessions simultanées ;
- compatibilité des versions de Windows supportées.

### 13.4 Tests de concurrence et de robustesse

- ouvrir et fermer des dizaines de sessions simulées ;
- changer d'onglet pendant une connexion ;
- fermer une fenêtre contenant plusieurs sessions ;
- détacher une vue ;
- couper le réseau pendant une opération ;
- provoquer un serveur lent ou bavard ;
- vérifier qu'une session bloquée n'immobilise pas l'UI ;
- vérifier l'absence de fuite mémoire sur des tests longs ;
- vérifier les limites de files et le backpressure.

### 13.5 Critères de release

Une version ne sort pas si :

- une session se ferme lors d'un simple changement d'onglet ;
- un crash d'un moteur fait tomber l'ensemble de l'application ;
- un secret apparaît dans un log ou un export par défaut ;
- une clé SSH modifiée est acceptée silencieusement ;
- un certificat RDP invalide est accepté par défaut ;
- une file d'événements peut croître sans limite ;
- l'installateur échoue sur une machine propre de la plateforme annoncée ;
- les dépendances natives ou leurs licences ne sont pas documentées.

---

## 14. CI/CD et qualité de livraison

### Pipeline de pull request

1. `cargo fmt --all -- --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. tests unitaires ;
4. tests d'intégration applicables ;
5. `cargo deny check` ;
6. `cargo audit` ;
7. build des crates sans dépendance plateforme non disponible ;
8. vérification de la documentation et des migrations.

### Pipeline de release

1. tag versionné ;
2. build par plateforme ;
3. tests sur runners natifs ;
4. génération des paquets ;
5. signature ;
6. SBOM ;
7. empreintes SHA-256 ;
8. publication des artefacts et notes de version ;
9. test d'installation et de mise à jour.

Les builds FreeRDP doivent être explicitement testés sur les runners correspondants ; un build Rust réussi ne prouve pas que le moteur RDP fonctionne.

---

## 15. Plan de développement par phases

### Phase 0 — Faisabilité et décisions techniques

**Objectif : éliminer les risques techniques majeurs avant de construire le produit.**

- créer un workspace Rust minimal ;
- compiler et lancer GPUI sur les OS ciblés ;
- compiler FreeRDP et appeler une API minimale via FFI ;
- établir une connexion RDP de test ;
- afficher une frame RDP dans GPUI ;
- connecter un client `russh` à un serveur de test ;
- afficher un terminal interactif ;
- vérifier `russh-sftp` ;
- vérifier le coffre-fort système ;
- produire un premier installateur local.

Livrables :
- prototypes séparés RDP et SSH ;
- tableau de compatibilité ;
- décision sur thread ou processus RDP ;
- décision sur la stratégie de rendu ;
- décision de packaging et licences.

**Gate :** ne pas commencer l'architecture complète tant que les deux protocoles ne sont pas démontrés sur la plateforme prioritaire.

### Phase 1 — Socle applicatif

- domaine et types ;
- configuration ;
- stockage SQLite ;
- gestion des credentials ;
- logging sécurisé ;
- Session Manager ;
- commandes et événements ;
- gestion des fenêtres et onglets avec sessions simulées.

**Gate :** tests prouvant qu'une session simulée survit au changement, déplacement et détachement d'onglet.

### Phase 2 — SSH fonctionnel

- connexion et authentification ;
- vérification des host keys ;
- terminal interactif ;
- gestion des états ;
- keepalive et timeouts ;
- reconnexion contrôlée ;
- plusieurs sessions simultanées ;
- SFTP si le terminal et le cycle de vie sont stables.

**Gate :** tests d'intégration SSH réussis et absence de fuite de secrets.

### Phase 3 — RDP fonctionnel

- wrapper FFI ;
- gestion de la boucle FreeRDP ;
- NLA/TLS ;
- rendu des frames ;
- clavier/souris ;
- redimensionnement ;
- presse-papiers selon la politique ;
- plusieurs sessions ;
- fermeture et reconnexion robustes.

**Gate :** tests Windows de référence réussis, y compris les scénarios de perte réseau et de fermeture pendant callbacks.

### Phase 4 — Consolidation produit

- import/export ;
- groupes et favoris ;
- gestion des erreurs ;
- préférences de session ;
- limites de ressources ;
- diagnostic exportable ;
- raccourcis et parcours d'utilisation ;
- tests de charge.

### Phase 5 — Packaging et release candidate

- installateurs propres ;
- signatures ;
- mises à jour ;
- migrations ;
- tests sur machines vierges ;
- revue sécurité ;
- audit des licences ;
- documentation utilisateur et administrateur.

### Phase 6 — Fonctionnalités avancées

À prioriser selon les retours et la stabilité :

- tunnels SSH ;
- jump hosts / bastions ;
- agent SSH ;
- gestion avancée SFTP ;
- RD Gateway ;
- redirections RDP supplémentaires ;
- multi-fenêtres avancé ;
- synchronisation chiffrée, uniquement si un besoin produit réel le justifie.

---

## 16. Risques et décisions à surveiller

| Risque | Impact | Réponse |
|---|---|---|
| Intégration FreeRDP/GPUI | Très élevé | Prototype de rendu en phase 0 |
| Thread-safety FreeRDP | Très élevé | Wrapper isolé, tests de callbacks |
| Packaging natif FreeRDP | Élevé | Build et installateur dès phase 0 |
| Compatibilité GPUI multi-OS | Élevé | Fixer les plateformes supportées |
| Changements d'API `russh` | Moyen | Versions verrouillées, tests d'intégration |
| Coffre-fort Linux indisponible | Moyen | Erreur explicite et documentation |
| Croissance mémoire RDP | Élevé | Backpressure et tests longue durée |
| Sessions masquées qui consomment trop | Moyen | Limiter le rendu, pas le transport |
| Licences des dépendances | Élevé | Audit avant distribution |
| Mises à jour incompatibles | Élevé | Migrations versionnées et rollback |

---

## 17. Décisions d'architecture à formaliser (ADR)

Créer un document ADR pour chaque décision structurante :

1. GPUI et versions Rust minimales.
2. FreeRDP : version, compilation, licence et mode d'intégration.
3. RDP dans un thread dédié ou processus worker.
4. Transport des frames RDP vers GPUI.
5. Terminal : `alacritty_terminal` ou alternative validée.
6. Runtime Tokio et intégration avec GPUI.
7. Bibliothèque de stockage et stratégie de migrations.
8. Abstraction du coffre-fort par OS.
9. Politique de reconnexion.
10. Formats d'installation et plateformes officiellement supportées.

Un ADR contient : contexte, options, décision, conséquences, risques et date.

---

## 18. Définition de « prêt pour une V1 »

La V1 est considérée comme prête lorsque :

- les connexions SSH et RDP fonctionnent réellement sur la plateforme annoncée ;
- plusieurs sessions des deux protocoles peuvent rester actives simultanément ;
- le changement d'onglet ne ferme pas une connexion ;
- les fenêtres et onglets peuvent être fermés sans comportement ambigu ;
- la déconnexion d'une session n'affecte pas les autres ;
- les secrets sont conservés dans le coffre-fort du système ;
- les clés SSH et certificats RDP sont vérifiés correctement ;
- les logs ne contiennent aucune donnée sensible ;
- les files et buffers sont bornés ;
- les tests automatisés et tests manuels de référence passent ;
- un utilisateur peut installer et désinstaller le logiciel sans installer Rust ;
- les mises à jour préservent les profils ;
- les licences et dépendances natives sont documentées ;
- les binaires de release sont signés lorsque la plateforme le permet.

---

## 19. Résumé des choix recommandés

| Couche | Choix |
|---|---|
| Langage | Rust stable |
| UI | GPUI |
| Async | Tokio |
| SSH | russh |
| SFTP | russh-sftp, compatibilité à valider |
| RDP | FreeRDP via FFI |
| Terminal | alacritty_terminal, à valider |
| Données | SQLite |
| Configuration | TOML + Serde |
| Secrets | Coffre-fort natif de l'OS |
| Logs | tracing |
| Erreurs | thiserror + anyhow |
| Tests | cargo nextest, proptest, tests d'intégration |
| Audit | cargo audit + cargo deny |
| Benchmarks | Criterion |
| CI | GitHub Actions |
| Distribution | MSI/EXE signé, DEB/RPM/AppImage selon validation, bundle macOS signé/notarisé |

**Ordre de priorité :** prouver FreeRDP + GPUI, prouver SSH + terminal, construire ensuite le Session Manager indépendant des vues, puis seulement assembler le produit complet.

La qualité du logiciel dépendra principalement de la robustesse du cycle de vie des sessions, de l'isolation du moteur RDP, de la sécurité des identifiants et de la discipline de packaging — pas du nombre de fonctionnalités ajoutées en premier.
