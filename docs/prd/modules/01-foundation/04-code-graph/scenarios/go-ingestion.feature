Feature: Go ingestion — the directory is the package

  # Go entered PRODUCTION_LANGUAGES additively (sensei-core#92): v1 never
  # read Go, so there is no producer to cut over from. Identity rules: the
  # import path relative to the module root (the DIRECTORY) is the
  # package identity — never the declared package name, which two
  # directories may share; a receiver method's container is its receiver
  # type; exportedness (uppercase first letter) is visibility; an
  # embedded interface is a stated Extends relation. Measured bar row and
  # ratchets live in quality::bar (b1 0.833 / b2 0.667 / b4 0.50 on the
  # vendored fixture, B8 collisions 0).

  # pinned: two_directories_declaring_one_package_name_mint_distinct_identities
  Scenario: the directory, not the declared name, is the package identity
    Given two directories that both declare `package store`, each with a type Repo
    When both files are walked
    Then the two Repo identities are distinct
    And each carries its own directory in its module segment

  # pinned: a_receiver_method_is_minted_under_its_receiver_type
  Scenario: a receiver method is minted under its receiver type
    Given `func (r *Repo) Find(id int) bool`
    When the file is walked
    Then Find is a Method whose identity sits under Repo
    And the container is the receiver's base type, pointer or not

  # pinned: exported_names_are_public_unexported_are_private
  Scenario: exportedness is visibility
    Given exported (Repo, Open) and unexported (cache, open) declarations
    When the file is walked
    Then the exported names are Public and the rest Private
    And visibility is read per name, never per block

  # pinned: an_import_binds_its_package_path
  Scenario: an import binds its package path
    Given imports of a bare path, a full module path, and an aliased path
    When the file is walked
    Then each import's specifier is its path_verbatim
    And an alias binds the alias, not the path's last segment

  # pinned: an_interface_embedding_another_is_an_extends_relation
  Scenario: an interface embedding another is an extends relation
    Given `type ReadWriter interface { Reader; Writer }`
    When the file is walked
    Then ReadWriter extends Reader and extends Writer
    And a struct embedding a type is a field, never an inheritance claim

  # pinned: module_path_is_the_relative_directory
  Scenario: the module path is the relative directory
    Given a file at internal/store/db.go under a module root
    When its module path is computed
    Then it is "internal/store"
    And a file at the root has an empty module path

  # pinned: type_segment_names_the_wrapped_type
  Scenario: a type expression names its wrapped type
    Given `*Repo`, `[]*Repo`, `map[string]*Repo`, `store.Repo`, `Repo[P]`
    When the type segment is reduced
    Then each names Repo
    And a function type names nothing and is an error, not a guess
