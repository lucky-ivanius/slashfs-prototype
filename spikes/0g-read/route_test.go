package main

import (
	"reflect"
	"testing"
)

func TestNodesForSegmentFollowsShardRule(t *testing.T) {
	nodes := []Node{
		{URL: "a", ShardID: 0, NumShard: 2},
		{URL: "b", ShardID: 1, NumShard: 2},
		{URL: "c", ShardID: 0, NumShard: 1}, // full replica
		{URL: "d", ShardID: 3, NumShard: 4},
		{URL: "e", ShardID: 1, NumShard: 4},
	}
	cases := map[uint64][]string{
		6: {"a", "c"},      // 6%2=0, 6%4=2
		7: {"b", "c", "d"}, // 7%2=1, 7%4=3
		9: {"b", "c", "e"}, // 9%2=1, 9%4=1
	}
	for seg, want := range cases {
		var got []string
		for _, n := range NodesForSegment(nodes, seg) {
			got = append(got, n.URL)
		}
		if !reflect.DeepEqual(got, want) {
			t.Errorf("segment %d: got %v, want %v", seg, got, want)
		}
	}
}
