# Analyseur d'espace disque

Outil Windows pour visualiser l'occupation du disque : scan d'un dossier,
treemap cliquable et liste détaillée. Interface GPUI (`gpui-kit`).

## Utilisation

1. Choisir un dossier (`Parcourir…` ou saisie directe) puis `Scanner`.
2. Cliquer un dossier dans la liste ou une cellule de la treemap pour
   naviguer. `Échap` remonte d'un niveau.
3. Onglets : `Enfants`, `Top 50` (plus gros fichiers), `Vides` (dossiers
   vraiment vides), `Anciens` (fichiers de plus de 180 jours), `Doublons`
   (groupes de fichiers identiques), `Comparaison` (delta avec un export
   JSON précédent).
4. Clic droit sur une cellule ou une ligne : ouvrir dans l'Explorateur,
   envoyer à la corbeille (jamais de suppression directe).
5. `Exporter` écrit un JSON du scan. Les exclusions (`node_modules`, `.git`,
   `target` par défaut) sont éditables. Le thème sombre, le tri et les
   exclusions sont persistés dans `%APPDATA%\space-analyzer\settings.json`.
6. Le bouton `Màj` vérifie la dernière release GitHub.

## Développement

```powershell
cargo test
cargo clippy --tests -- -D warnings
cargo build --release
```

Le binaire `target/release/space-analyzer.exe` est autonome. Les releases
GitHub (`vX.Y.Z`) sont construites par `.github/workflows/release.yml` après
la validation `fmt` / `clippy` / `test`.
