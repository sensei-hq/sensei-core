Feature: Kotlin ingestion — identity rules and the two open shapes

  # Kotlin cut over to this indexer (PRODUCTION_LANGUAGES) ahead of its
  # scenarios; this file pins the landed behaviour (sensei-core#85) and
  # gaps the two measured open shapes. Identity rules: the declared
  # package is the namespace (module segment empty, as Java/C#); a
  # container is a path (Outer.Inner); a body does not declare members of
  # its enclosing type. Spec: docs/spec/indexer/README.md per-language
  # state (table corrected with this file — code is ahead of the table).

  # pinned: the_file_states_its_own_package
  Scenario: the declared package is authoritative over the directory
    Given a Kotlin file whose directory disagrees with its package line
    When it is walked
    Then every declaration's identity carries the declared package
    And the module segment is empty

  # pinned: a_top_level_function_is_declared_by_the_file
  Scenario: top-level declarations belong to the file container
    Given a top-level fun outside any class
    When the file is walked
    Then the function is declared by the file, not dropped or mis-homed
      under a type

  # pinned: a_primary_constructor_declares_its_val_parameters
  Scenario: primary-constructor val parameters are properties
    Given `class User(val id: Int)`
    When the file is walked
    Then `id` is a property of User, with the constructor parameter's identity

  # pinned: a_nested_type_is_named_under_the_type_that_encloses_it
  Scenario: a nested type's container is a path
    Given a type nested inside another type
    When identities are minted
    Then the nested type's container is Outer.Inner — the enclosing path,
      not the leaf name alone

  # pinned: a_local_val_is_not_a_property_of_the_class
  Scenario: a body does not declare members of its enclosing type
    Given a local val inside a function body in a class
    When the file is walked
    Then the local is not a property of the enclosing class

  # pinned: an_object_is_a_type_and_an_anonymous_companion_is_named
  Scenario: object is a type; an anonymous companion is named Companion
    Given an object declaration and an anonymous companion object
    When the file is walked
    Then the object mints a type identity under its own name
    And the anonymous companion mints under the name Companion

  # pinned: an_overload_set_is_one_callable_and_an_arm_per_signature
  Scenario: an overload set is one callable with an arm per signature
    Given overloaded functions sharing a name and container
    When the file is walked
    Then they mint one callable identity
    And each signature is an arm of it

  # pinned: a_type_expression_names_its_own_type
  Scenario: a type expression names its own type
    Given a Kotlin type expression in declaration position
    When it is reduced to what it names
    Then it resolves to that type's identity segment

  # pinned: a_type_expression_that_names_nothing_is_an_error
  Scenario: a type expression that names nothing is an error, not a guess
    Given a type expression with no nameable type
    When it is reduced
    Then reduction fails rather than minting a fabricated segment

  # pinned: is_test_path_detects_test_files_by_convention
  Scenario: Kotlin test classes are classified by *Test/*Tests/*IT names
    Given a Kotlin file whose class name ends in Test, Tests, or IT
    When test classification runs for the kotlin language
    Then the path classifies as test
    And the suffix rule does not leak into non-JVM languages

  # gap: sensei-core#83 (was pinned: SENSEI_CORPUS env-gated manual ratchet)
  Scenario: the collision ratchet holds at the measured residue
    Given the measured Kotlin corpus used by the ratchet test
    When identities are minted for every declaration
    Then colliding identities stay at or below the measured 39
    And any rise outside the two known shapes fails the ratchet when run
      against the corpus (manual SENSEI_CORPUS harness — see #82 allowlist)

  # gap: sensei-core#85 — Android product flavours: app/src/<flavour>/Color.kt
  # in several source sets declares the same package and top-level properties;
  # exactly one compiles per build. The walk is handed one file; a Gradle
  # source set is a placement fact. Tracked by the ratchet above.
  Scenario: flavour variants of one declaration do not collide identities
    Given Color.kt under two flavour source sets, same package and names
    When both are walked
    Then their declarations mint distinct identities
    And the ratchet count falls below the flavour share of the residue

  # gap: sensei-core#85 — anonymous object expressions: three
  # `val M = object : Migration(...) { override fun migrate(...) }` in one
  # file mint one identity for `migrate`. Wanted: naming by the property the
  # object is assigned to (TypeScript's "function assigned to a name" shape).
  Scenario: an anonymous object expression is named by its assigned property
    Given two anonymous object expressions assigned to different properties
    When the file is walked
    Then their members mint distinct identities under their properties
    And the ratchet count falls by the anonymous-object share

  # gap: sensei-core#85 — the adapter claims .kts (build scripts) but no
  # test pins .kts-specific behaviour yet.
  Scenario: a .kts build script is walked as Kotlin
    Given a Gradle build script (build.gradle.kts)
    When the scan reaches it
    Then it is classified kotlin and walked by the Kotlin adapter
    And its top-level declarations belong to the file container
