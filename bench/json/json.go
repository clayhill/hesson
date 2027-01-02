package main

import (
	"encoding/json"
	"fmt"
	"os"
)

type User struct {
	ID     int    `json:"id"`
	Name   string `json:"name"`
	Email  string `json:"email"`
	Active bool   `json:"active"`
	Scores []int  `json:"scores"`
}

func main() {
	text, err := os.ReadFile(os.Args[1])
	if err != nil {
		panic(err)
	}
	var users, active []User
	if err := json.Unmarshal(text, &users); err != nil {
		panic(err)
	}
	total := 0
	for _, u := range users {
		if u.Active {
			active = append(active, u)
			for _, s := range u.Scores {
				total += s
			}
		}
	}
	fmt.Println(total)
	out, err := json.Marshal(active)
	if err != nil {
		panic(err)
	}
	fmt.Println(len(out))
}
