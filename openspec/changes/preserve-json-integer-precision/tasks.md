# Tasks

## 1. Preserve exact JSON integers

- [ ] 1.1 Pin json5 to 1.3.3 in the resource-control manifest and retain the locked version.
- [ ] 1.2 Include the Resource file path and physical NDJSON line in their parse errors while preserving the decoder's numeric range detail.

## 2. Verify the decoding contract

- [ ] 2.1 Add Resource file and response decoder regression tests for both exact boundaries and the first out-of-range integer on each side.
