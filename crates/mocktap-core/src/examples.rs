/// Built-in Petstore OpenAPI 3.1 example used by `mocktap init --example` and `--demo`.
pub const EXAMPLE_OPENAPI_YAML: &str = r##"openapi: 3.1.0
info:
  title: Mocktap Petstore API
  version: 1.0.0
  description: Demo OpenAPI 3.1 specification bundled with mocktap.
servers:
  - url: http://127.0.0.1:4010
paths:
  /pets:
    get:
      operationId: listPets
      summary: List all pets
      parameters:
        - name: limit
          in: query
          required: false
          schema:
            type: integer
            minimum: 1
            maximum: 100
        - name: status
          in: query
          required: false
          schema:
            type: string
            enum: [available, pending, sold]
      responses:
        "200":
          description: A list of pets
          headers:
            X-Rate-Limit:
              schema:
                type: integer
                example: 1000
          content:
            application/json:
              example:
                - id: "550e8400-e29b-41d4-a716-446655440000"
                  name: "Milo"
                  status: "available"
                  age: 3
                  ownerEmail: "alice@example.com"
                  createdAt: "2026-01-15T09:30:00Z"
                - id: "550e8400-e29b-41d4-a716-446655440001"
                  name: "Luna"
                  status: "pending"
                  age: 2
                  ownerEmail: "bob@example.com"
                  createdAt: "2026-01-16T14:00:00Z"
              schema:
                type: array
                minItems: 2
                maxItems: 4
                items:
                  $ref: "#/components/schemas/Pet"
    post:
      operationId: createPet
      summary: Create a new pet
      requestBody:
        required: true
        content:
          application/json:
            schema:
              $ref: "#/components/schemas/NewPet"
      responses:
        "201":
          description: Pet created
          content:
            application/json:
              schema:
                $ref: "#/components/schemas/Pet"
        "400":
          description: Invalid payload
          content:
            application/json:
              examples:
                validation_error:
                  value:
                    code: "INVALID_PET"
                    message: "Pet name is required"
              schema:
                $ref: "#/components/schemas/Error"
  /pets/{petId}:
    get:
      operationId: getPetById
      summary: Get a pet by ID
      parameters:
        - name: petId
          in: path
          required: true
          schema:
            type: string
            format: uuid
      responses:
        "200":
          description: Expected response to a valid request
          content:
            application/json:
              schema:
                $ref: "#/components/schemas/Pet"
        "404":
          description: Pet not found
          content:
            application/json:
              examples:
                not_found:
                  value:
                    code: "NOT_FOUND"
                    message: "No pet matches the requested petId"
              schema:
                $ref: "#/components/schemas/Error"
    delete:
      operationId: deletePet
      summary: Delete a pet
      parameters:
        - name: petId
          in: path
          required: true
          schema:
            type: string
            format: uuid
      responses:
        "204":
          description: Pet deleted
components:
  schemas:
    Pet:
      type: object
      required: [id, name, status]
      properties:
        id:
          type: string
          format: uuid
        name:
          type: string
          minLength: 2
          maxLength: 32
          example: "Milo"
        status:
          type: string
          enum: [available, pending, sold]
        age:
          type: integer
          minimum: 0
          maximum: 25
        ownerEmail:
          type: string
          format: email
        website:
          type: ["string", "null"]
          format: uri
        createdAt:
          type: string
          format: date-time
    NewPet:
      type: object
      required: [name, status]
      properties:
        name:
          type: string
          minLength: 2
          maxLength: 32
        status:
          type: string
          enum: [available, pending, sold]
        age:
          type: integer
          minimum: 0
          maximum: 25
        ownerEmail:
          type: string
          format: email
    Error:
      type: object
      required: [code, message]
      properties:
        code:
          type: string
        message:
          type: string
"##;

/// Built-in `db.json` example used by `mocktap init --example` and `mocktap json --demo`.
pub const EXAMPLE_DB_JSON: &str = r#"{
  "posts": [
    { "id": 1, "title": "Introducing mocktap in Rust", "author": "alice", "views": 1420, "published": true },
    { "id": 2, "title": "Zero-config REST APIs without Node.js", "author": "bob", "views": 980, "published": true },
    { "id": 3, "title": "OpenAPI 3.1 Contract Validation in CI", "author": "alice", "views": 2310, "published": true },
    { "id": 4, "title": "Draft: Benchmark notes", "author": "charlie", "views": 45, "published": false }
  ],
  "comments": [
    { "id": 1, "postId": 1, "author": "bob", "body": "Blazing fast cold start!" },
    { "id": 2, "postId": 1, "author": "charlie", "body": "Drop-in replacement for Prism + json-server." },
    { "id": 3, "postId": 3, "author": "alice", "body": "CI contract gate caught a breaking response change." }
  ],
  "profile": {
    "name": "mocktap",
    "version": "1.0.0"
  }
}
"#;
