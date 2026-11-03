package main

// Node is a storage node and the shard of the flow it stores, as reported by
// the indexer (indexer_getShardedNodes) or by zgs_getShardConfig.
type Node struct {
	URL      string
	ShardID  uint64
	NumShard uint64
}

// NodesForSegment returns, in input order, the nodes that store the given
// global segment: those with numShard < 2 (full replicas) or with
// segment % numShard == shardId.
func NodesForSegment(nodes []Node, globalSegment uint64) []Node {
	var out []Node
	for _, n := range nodes {
		if n.NumShard < 2 || globalSegment%n.NumShard == n.ShardID {
			out = append(out, n)
		}
	}
	return out
}
