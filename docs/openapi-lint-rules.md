# OpenAPI Lint Rules

The CI workflow `.github/workflows/openapi-lint.yml` validates `openapi.yaml` in two passes.

## Pass 1 — Redocly structural lint

Run via `npx @redocly/cli lint openapi.yaml --config .redocly.yaml`, using the rules in `.redocly.yaml`.

| Rule | Severity | What it catches |
|------|----------|-----------------|
| `no-unresolved-refs` | error | Any `$ref` that points to a schema, response, or parameter that does not exist in the document. |
| `spec-strict-refs` | error | `$ref` values that violate the OpenAPI spec structure. |
| `response-contains-property` | error | `200`, `201`, and `202` responses that declare no `content` schema at all. |
| `operation-operationId` | warn | Operations missing an `operationId`. |
| `operation-summary` | warn | Operations missing a `summary`. |
| `tag-description` | warn | Tags declared in `tags:` with no `description`. |
| `no-inline-enums` | warn | Enums defined inline rather than as a reusable schema component. |

The base ruleset is `recommended`, which also enforces correct HTTP method usage, valid parameter definitions, and consistent `security` declarations.

## Pass 2 — Response schema coverage script

A small Node.js script runs after Redocly and applies two additional checks that Redocly's built-in rules do not cover.

### Rule: every 2xx response has a schema

For every operation and every response with a `2xx` status code (except `204 No Content`), the script checks that at least one of the following is true:

- The response has a `content` block with at least one media type that declares a `schema`.
- The response is a `$ref` to an entry in `#/components/responses/`.

A `204` is exempt because it intentionally carries no body.

### Rule: every error response uses `ApiError`

For every `4xx` or `5xx` response, the script checks that at least one of the following is true:

- The response is a `$ref` to an entry in `#/components/responses/` (all shared error responses already reference `ApiError`).
- The inline response content schema is a `$ref` that includes `ApiError`.

The `ApiError` schema (defined in `components/schemas/ApiError`) requires `error` (human-readable string) and `code` (machine-readable enum). Matching on `code` rather than `error` is the intended client contract.

## Adding a new endpoint

1. Add the path and operation to `openapi.yaml`.
2. For every `2xx` response that returns a body, add a `schema` or reference a component schema.
3. For every `4xx`/`5xx` response, use `$ref: '#/components/responses/BadRequest'` (or `Unauthorized`, `NotFound`, `UnsupportedMediaType`) rather than writing an inline response. These shared responses all point to `ApiError`.
4. Run `npx @redocly/cli lint openapi.yaml --config .redocly.yaml` locally to catch issues before pushing.
