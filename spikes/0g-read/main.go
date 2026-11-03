// Command 0g-read is the throwaway Phase 0 spike for issue #2: can 0G serve
// "open without downloading first" through the SPEC §5.4 read path?
//
//	0g-read upload -network galileo -key-file ~/.config/proofs-spike/key
//	0g-read bench  -uploads uploads-galileo.json
//	0g-read report results-*.json
package main

import (
	"fmt"
	"os"
)

func main() {
	if len(os.Args) < 2 {
		fmt.Fprintln(os.Stderr, "usage: 0g-read upload|bench|report [flags]")
		os.Exit(2)
	}
	var err error
	switch os.Args[1] {
	case "upload":
		err = cmdUpload(os.Args[2:])
	case "bench":
		err = cmdBench(os.Args[2:])
	case "report":
		err = cmdReport(os.Args[2:])
	default:
		err = fmt.Errorf("unknown command %q", os.Args[1])
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, "error:", err)
		os.Exit(1)
	}
}
