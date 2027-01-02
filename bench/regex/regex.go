package main

import (
	"fmt"
	"os"
	"regexp"
)

func main() {
	data, err := os.ReadFile(os.Args[1])
	if err != nil {
		panic(err)
	}
	text := string(data)
	fmt.Println(len(regexp.MustCompile(`\b[a-z]+ing\b`).FindAllString(text, -1)))
	fmt.Println(len(regexp.MustCompile(`[\w.]+@[\w.]+\.\w+`).FindAllString(text, -1)))
	swap := regexp.MustCompile(`(\w+)@(\w+)`)
	fmt.Println(len(swap.ReplaceAllString(text, "$2 at $1")))
}
