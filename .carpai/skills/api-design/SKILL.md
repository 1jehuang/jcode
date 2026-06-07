---
name: api-design
description: Design consistent, versioned, well-documented APIs. Review endpoint structure, error handling, pagination, and backwards compatibility.
allowed-tools: bash, read, grep
version: "1.0"
category: design
---

# API Design — Principles

## REST Conventions
- Nouns for resources: `/users`, `/sessions`, NOT `/getUser`
- HTTP verbs for actions: GET(read), POST(create), PUT(update), DELETE
- Version in URL: `/v1/users`, `/v2/users`
- Pagination: `?page=1&limit=20`, return `X-Total-Count` header
- Consistent error format: `{ "error": { "code": "...", "message": "..." } }`

## gRPC Conventions
- Service names: PascalCase (`UserService`)
- RPC names: VerbNoun (`GetUser`, `ListUsers`, `CreateUser`)
- Use `google.protobuf.Timestamp`, not raw integers
- Always add `reserved` fields for future-proofing

## Rules
- Backwards compatible unless major version bump
- Every endpoint returns errors in consistent format
- Rate limit headers: `X-RateLimit-Remaining`, `X-RateLimit-Reset`
- Deprecation: add `Deprecation: true` header, remove in next major
