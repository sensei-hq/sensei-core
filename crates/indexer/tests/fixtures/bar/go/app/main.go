package main

import "fmt"

// main exercises the cross-package shape: a qualified call and a
// qualified type from the sibling fixture package.
func main() {
	repo, err := OpenDefault()
	if err != nil {
		fmt.Println(err)
		return
	}
	fmt.Println(repo.Find(1))
}

// OpenDefault is a same-package function returning the store type by
// construction through the sibling package's constructor shape.
func OpenDefault() (*Repo, error) {
	return &Repo{ID: 1}, nil
}

// Repo mirrors the store package's type name for the fixture's
// same-package references; the qualified uses below are the ladder's.
type Repo struct {
	ID int
}

func (r *Repo) Find(id int) bool { return r.ID == id }
