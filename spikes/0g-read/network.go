package main

import (
	"encoding/json"
	"fmt"
	"math/rand/v2"
	"os"
)

// Network is one 0G deployment (SPEC §2: Galileo for development, mainnet for the alpha).
type Network struct {
	Name    string
	EVMRPC  string
	Indexer string
}

var networks = map[string]Network{
	"galileo": {Name: "galileo", EVMRPC: "https://evmrpc-testnet.0g.ai", Indexer: "https://indexer-storage-testnet-turbo.0g.ai"},
	"mainnet": {Name: "mainnet", EVMRPC: "https://evmrpc.0g.ai", Indexer: "https://indexer-storage-turbo.0g.ai"},
}

func lookupNetwork(name string) (Network, error) {
	n, ok := networks[name]
	if !ok {
		return Network{}, fmt.Errorf("unknown network %q (want galileo or mainnet)", name)
	}
	return n, nil
}

// UploadedFile is one test file on 0G. Its content is regenerated from Seed,
// so reads can be checked byte for byte without keeping a copy.
type UploadedFile struct {
	Role            string `json:"role"` // "random" or "seq"
	Root            string `json:"root"`
	TxHash          string `json:"txHash"`
	TxSeq           uint64 `json:"txSeq"`
	Size            uint64 `json:"size"`
	StartEntryIndex uint64 `json:"startEntryIndex"`
	Seed            uint64 `json:"seed"`
}

type UploadsFile struct {
	Network string         `json:"network"`
	Files   []UploadedFile `json:"files"`
}

func (f UploadedFile) Tx() FileTx { return FileTx{StartEntryIndex: f.StartEntryIndex, Size: f.Size} }

// Content returns the file's bytes, generated deterministically from seed.
func Content(seed, size uint64) []byte {
	var key [32]byte
	for i := range 4 {
		for b := range 8 {
			key[i*8+b] = byte(seed >> (8 * b))
		}
		key[i*8] ^= byte(i)
	}
	buf := make([]byte, size)
	rand.NewChaCha8(key).Read(buf)
	return buf
}

func readUploads(path string) (UploadsFile, error) {
	var u UploadsFile
	b, err := os.ReadFile(path)
	if err != nil {
		return u, err
	}
	return u, json.Unmarshal(b, &u)
}

func writeJSON(path string, v any) error {
	b, err := json.MarshalIndent(v, "", "  ")
	if err != nil {
		return err
	}
	return os.WriteFile(path, append(b, '\n'), 0o644)
}
