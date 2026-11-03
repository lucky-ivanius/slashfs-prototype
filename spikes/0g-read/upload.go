package main

import (
	"context"
	"flag"
	"fmt"
	"math/big"
	"math/rand/v2"
	"os"
	"strings"
	"time"

	zg_common "github.com/0gfoundation/0g-storage-client/common"
	"github.com/0gfoundation/0g-storage-client/common/blockchain"
	"github.com/0gfoundation/0g-storage-client/core"
	"github.com/0gfoundation/0g-storage-client/indexer"
	"github.com/0gfoundation/0g-storage-client/transfer"
	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/crypto"
	providers "github.com/openweb3/go-rpc-provider/provider_wrapper"
	"github.com/sirupsen/logrus"
)

// spikeTag marks every upload so it is recognisable on chain.
var spikeTag = []byte("proofs-spike-0g-read")

func cmdUpload(args []string) error {
	fs := flag.NewFlagSet("upload", flag.ExitOnError)
	netName := fs.String("network", "galileo", "galileo or mainnet")
	keyFile := fs.String("key-file", "", "file holding the funded wallet's hex private key (never pass the key itself)")
	random := fs.Int("random", 4, "number of files for random reads")
	seq := fs.Int("seq", 2, "number of files for sequential reads")
	sizeMiB := fs.Uint64("size-mib", 64, "size of each file in MiB (64 MiB is a power of two, so no 0G padding)")
	out := fs.String("out", "", "uploads JSON to write (default uploads-<network>.json)")
	fs.Parse(args)

	nw, err := lookupNetwork(*netName)
	if err != nil {
		return err
	}
	if *out == "" {
		*out = "uploads-" + nw.Name + ".json"
	}
	raw, err := os.ReadFile(*keyFile)
	if err != nil {
		return fmt.Errorf("read key file: %w", err)
	}
	key := strings.TrimPrefix(strings.TrimSpace(string(raw)), "0x")
	priv, err := crypto.HexToECDSA(key)
	if err != nil {
		return fmt.Errorf("parse key: %w", err)
	}
	addr := crypto.PubkeyToAddress(priv.PublicKey)

	ctx := context.Background()
	popt := providers.Option{RetryCount: 5, RetryInterval: 5 * time.Second, RequestTimeout: 60 * time.Second}
	w3 := blockchain.MustNewWeb3(nw.EVMRPC, key, popt)
	defer w3.Close()
	ic, err := indexer.NewClient(nw.Indexer, indexer.IndexerClientOption{
		ProviderOption: popt,
		LogOption:      zg_common.LogOption{Logger: logrus.StandardLogger()},
		FullTrusted:    true,
		Routines:       8,
	})
	if err != nil {
		return err
	}
	defer ic.Close()

	before, err := balance(ctx, w3Balance(nw.EVMRPC), addr)
	if err != nil {
		return err
	}
	fmt.Printf("network=%s wallet=%s balance=%s 0G\n", nw.Name, addr.Hex(), fmtOG(before))

	uploads := UploadsFile{Network: nw.Name}
	if prev, err := readUploads(*out); err == nil && prev.Network == nw.Name {
		uploads = prev // resume: keep files already uploaded
	}
	rpc := NewRPC(0)
	size := *sizeMiB << 20
	want := map[string]int{"random": *random, "seq": *seq}
	for _, role := range []string{"random", "seq"} {
		have := 0
		for _, f := range uploads.Files {
			if f.Role == role {
				have++
			}
		}
		for i := have; i < want[role]; i++ {
			seed := rand.Uint64()
			data, err := core.NewDataInMemory(Content(seed, size))
			if err != nil {
				return err
			}
			start := time.Now()
			fmt.Printf("uploading %s file %d/%d (%d MiB, seed %d)\n", role, i+1, want[role], *sizeMiB, seed)
			txHashes, roots, err := ic.SplitableUpload(ctx, w3, data, transfer.UploadOption{
				Tags:             spikeTag,
				FinalityRequired: transfer.FileFinalized,
				TaskSize:         10,
				ExpectedReplica:  1,
				SkipTx:           true,
				FastMode:         true,
				Method:           "min",
				FullTrusted:      true,
				BatchSize:        10,
			})
			if err != nil {
				return fmt.Errorf("upload: %w", err)
			}
			if len(roots) != 1 {
				return fmt.Errorf("expected one root, got %d", len(roots))
			}
			info, err := findFileInfo(ctx, rpc, nw, roots[0])
			if err != nil {
				return err
			}
			f := UploadedFile{
				Role: role, Root: roots[0].Hex(), TxSeq: info.Tx.Seq, Size: info.Tx.Size,
				StartEntryIndex: info.Tx.StartEntryIndex, Seed: seed,
			}
			if len(txHashes) > 0 {
				f.TxHash = txHashes[0].Hex()
			}
			uploads.Files = append(uploads.Files, f)
			if err := writeJSON(*out, uploads); err != nil {
				return err
			}
			fmt.Printf("  done in %s: txSeq=%d root=%s startEntry=%d\n", time.Since(start).Round(time.Second), f.TxSeq, f.Root, f.StartEntryIndex)
		}
	}
	after, err := balance(ctx, w3Balance(nw.EVMRPC), addr)
	if err != nil {
		return err
	}
	fmt.Printf("balance after=%s 0G (spent %s 0G)\n", fmtOG(after), fmtOG(new(big.Int).Sub(before, after)))
	return nil
}

// findFileInfo asks the trusted nodes for the file's on-chain record.
func findFileInfo(ctx context.Context, rpc *RPC, nw Network, root common.Hash) (fileInfo, error) {
	var sn shardedNodes
	if _, _, err := rpc.Call(ctx, nw.Indexer, "indexer_getShardedNodes", nil, &sn); err != nil {
		return fileInfo{}, err
	}
	for _, n := range sn.Trusted {
		var fi fileInfo
		if _, ok, err := rpc.Call(ctx, n.URL, "zgs_getFileInfo", []any{root.Hex(), true}, &fi); err == nil && ok && fi.Finalized {
			return fi, nil
		}
	}
	return fileInfo{}, fmt.Errorf("no trusted node reports %s as finalized", root.Hex())
}

type w3Balance string

func balance(ctx context.Context, url w3Balance, addr common.Address) (*big.Int, error) {
	var hex string
	if _, _, err := NewRPC(0).Call(ctx, string(url), "eth_getBalance", []any{addr.Hex(), "latest"}, &hex); err != nil {
		return nil, err
	}
	v, ok := new(big.Int).SetString(strings.TrimPrefix(hex, "0x"), 16)
	if !ok {
		return nil, fmt.Errorf("bad balance %q", hex)
	}
	return v, nil
}

func fmtOG(wei *big.Int) string {
	f, _ := new(big.Float).Quo(new(big.Float).SetInt(wei), big.NewFloat(1e18)).Float64()
	return fmt.Sprintf("%.6f", f)
}
