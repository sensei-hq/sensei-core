package store

import "fmt"

// Repo is the bar fixture's aggregate root: stated fields, stated
// receiver methods, and a constructor-shaped package function.
type Repo struct {
	ID   int
	Name string
	cache *Cache
}

// Cache is embedded by value in other fixtures' structs and held by Repo.
type Cache struct {
	Hits int
}

// Reader and Writer are the embedded interfaces ReadWriter composes.
type Reader interface {
	Read(id int) (string, error)
}

type Writer interface {
	Write(id int, name string) error
}

// ReadWriter states its inheritance the only way Go states it: embedding.
type ReadWriter interface {
	Reader
	Writer
}

// DefaultRepo is built at package level — a construction edge in a var spec.
var DefaultRepo = &Repo{ID: 0, Name: "default"}

// Open builds a Repo and names its type in the result.
func Open(name string) (*Repo, error) {
	r := &Repo{Name: name, cache: &Cache{}}
	fmt.Println(r.Name)
	return r, nil
}

// Find is a receiver method on *Repo.
func (r *Repo) Find(id int) bool {
	return r.ID == id
}

// Close is a receiver method returning the builtin error type.
func (r *Repo) Close() error {
	fmt.Println(r.cache.Hits)
	return nil
}

// Describe states a parameter and result in the signature itself.
func Describe(r *Repo) string {
	return r.Name
}
