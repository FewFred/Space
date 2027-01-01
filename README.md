# Analyseur d'espace disque

Analyseur d'espace disque en Rust et GPUI.

## Fonctionnement

1. Choisir un dossier (champ de saisie ou bouton « Parcourir… »).
2. Lancer le scan. Le parcours se fait hors du thread UI, avec annulation possible.
3. Explorer le résultat :
   - Liste des enfants du dossier courant, triés par taille décroissante.
   - Treemap proportionnel aux tailles.
   - Fil d'Ariane pour remonter dans l'arborescence.
4. Clic gauche sur une cellule ou une ligne : entrer dans le dossier.
5. Clic droit sur une cellule : ouvrir le dossier dans l'Explorateur Windows.

Les liens symboliques et les points de jonction Windows (reparse points) sont ignorés.

## Compilation

```bash
cargo build --release
```

L'exécutable se trouve dans `target/release/space-analyzer.exe`.

Tests :

```bash
cargo test
```

## Stack

- GPUI via `gpui-kit` (interface, thème warm monochrome).
- `jwalk` pour le parcours du disque.
- `rfd` pour la sélection de dossier.
- `winresource` pour embarquer l'icône Windows.

## Structure

- `src/main.rs` : scan, construction de l'arbre, treemap et interface.
- `build.rs` : ressource Windows (icône, métadonnées).
- `assets/icon.ico` : icône de l'application.

## Release

Les versions sont publiées sur GitHub : exécutable Windows autonome, sans installation. Historique des versions : `CHANGELOG.md`.
