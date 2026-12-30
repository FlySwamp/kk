# Client d'exemple

Il prouve que [`docs/interface.md`](../../docs/interface.md) est juste : il déroule les six scénarios sur le vrai backend.
Types tirés de `openapi.json` (`src/api.d.ts`). Il faut Node 24.

1. Construire le backend : `cargo build -p film-server` (autre binaire : variable `FILM_SERVER`).
2. `npm ci`
3. `npm test` : vérifie les types, lance un faux addon et le backend, joue les scénarios.
4. Contrat changé : `npm run generate`, puis `npm test`.
