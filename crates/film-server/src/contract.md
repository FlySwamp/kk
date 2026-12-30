The engine of a movie and series app. It returns data and codes, never words, colors or layout.

- Times are Unix milliseconds. Durations and positions are milliseconds.
- `/v1` only grows: ignore the fields and the enum values you do not know.
- Every error has the same shape. Choose what to display from `code`, never from `message`.
- A `POST` sent again with the same `Idempotency-Key` header returns the first answer and does nothing twice.
