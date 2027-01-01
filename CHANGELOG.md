# Changelog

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
