# Changelog

## 0.4.0

- Correctifs de l'audit ponytail : doublons vérifiés octet par octet hors
  thread UI, corbeille synchronisée avec l'arbre, confirmation de doublons
  réinitialisée au changement d'onglet, `Vides` sans faux positifs,
  raccourcis ignorés dans les champs de saisie, vérification de mise à jour
  asynchrone.
- Cache des lignes et du récapitulatif par type, menu contextuel sur les
  lignes de liste, treemap colorée par type de fichier.
- Code découpé en modules (`model`, `scanner`, `treemap`, `analysis`,
  `persistence`, `ui`). 17 tests.
- Workflow de release : validation du tag `vX.Y.Z` contre `Cargo.toml`.

## 0.3.1

- Correctif : les boîtes de dialogue (Parcourir, Exporter, Comparaison) tournent sur un thread dédié, plus de blocage du thread UI.
- Correctif : lien de mise à jour (off-by-one sur le tag Git), `raw_arg` pour `explorer /select`.
- Correctif : thème clair complet après bascule depuis le sombre, exclusions persistées à chaque scan (liste vide autorisée), scans concurrents bloqués.
- Doublons : ordre déterministe, `trash::delete_all`, erreurs remontées. Comparaison limitée aux fichiers avec tailles formatées.
- Build : LTO thin, opt-level 2 sur les dépendances, debug allégé, job de vérification séparé du job de release.

## 0.3.0

- Top 50 fichiers, doublons (hash FNV-1a, corbeille en masse), dossiers vides, fichiers de plus de 180 jours.
- Répartition par type (images, vidéos, audio, archives, documents, code).
- Comparaison de deux scans via export JSON.
- Menu contextuel (clic droit) : ouvrir, corbeille.
- Exclusions éditables, réglages persistants (thème, tri, exclusions).
- Navigation clavier dans la liste (flèches, Entrée).
- Compteur d'entrées illisibles, vérification de mise à jour GitHub.

## 0.2.0

- Suppression vers la corbeille (double clic droit sur une cellule).
- Exclusions : `node_modules`, `.git`, `target`.
- Export JSON du scan.
- Tri cyclable et filtre par nom dans la liste.
- Historique des 5 derniers dossiers, persisté dans `%APPDATA%\space-analyzer\history.json`.
- Thème sombre / clair.
- Raccourcis : `Entrée` pour scanner, `Échap` pour remonter.
- CI GitHub Actions : tests, clippy et release automatique sur tag `v*`.

## 0.1.0

- Première version : scan, treemap, liste triée par taille, navigation, ouverture dans l'Explorateur.
