import { useMemo, useState } from "react";
import ForceGraph2D from "react-force-graph-2d";
import type { Neo4jGraphData, Neo4jNode, Neo4jRelationship } from "../../api/types";
import type { ExpandNeo4jNeighbors, Neo4jNeighborPage } from "../../api/neo4j";
import { extractApiError } from "../../api/errors";
import { Neo4jNodeInspector, type Neo4jNodeInspectorSelection } from "./Neo4jNodeInspector";

interface Props {
  graph: Neo4jGraphData;
  expand?: ExpandNeo4jNeighbors;
}

interface GraphNodeDatum {
  id: string;
  label: string;
  color: string;
  node: Neo4jNode;
}

interface GraphLinkDatum {
  source: string;
  target: string;
  label: string;
  relationship: Neo4jRelationship;
}

const PALETTE = ["#e5c07b", "#79c0ff", "#56d364", "#f0883e", "#bc8cff", "#f85149", "#8b949e"];

function hashLabel(label: string): number {
  let hash = 0;
  for (let i = 0; i < label.length; i++) {
    hash = (hash * 31 + label.charCodeAt(i)) >>> 0;
  }
  return hash;
}

function colorForLabels(labels: string[]): string {
  const first = labels[0] ?? "";
  return PALETTE[hashLabel(first) % PALETTE.length];
}

function displayLabel(node: Neo4jNode): string {
  const props = node.properties as Record<string, unknown> | null;
  const name = props && typeof props === "object" ? props.name ?? props.title : undefined;
  if (typeof name === "string" && name.length > 0) return name;
  const label = node.labels[0] ?? "Node";
  const shortId = node.elementId.slice(-6);
  return `${label} #${shortId}`;
}

export function Neo4jGraphView(props: Props) {
  const [snapshot, setSnapshot] = useState({ graph: props.graph, version: 0 });
  if (snapshot.graph !== props.graph) {
    setSnapshot({ graph: props.graph, version: snapshot.version + 1 });
  }
  return <GraphSnapshot key={snapshot.version} {...props} />;
}

function GraphSnapshot({ graph, expand }: Props) {
  const [selected, setSelected] = useState<{ kind: "node" | "relationship"; id: string } | null>(null);
  const [expansions, setExpansions] = useState(new Map<string, Neo4jNeighborPage>());
  const [loading, setLoading] = useState(new Set<string>());
  const [errors, setErrors] = useState(new Map<string, string>());

  async function load(nodeId: string, cursor: string | null) {
    if (!expand || loading.has(nodeId)) return;
    setLoading((previous) => new Set(previous).add(nodeId));
    setErrors((previous) => {
      const next = new Map(previous);
      next.delete(nodeId);
      return next;
    });
    try {
      const page = await expand(nodeId, cursor);
      setExpansions((previous) => {
        const existing = previous.get(nodeId);
        const nodes = new Map(existing?.nodes.map((node) => [node.elementId, node]));
        const relationships = new Map(existing?.relationships.map((edge) => [edge.elementId, edge]));
        for (const node of page.nodes) nodes.set(node.elementId, node);
        for (const edge of page.relationships) relationships.set(edge.elementId, edge);
        return new Map(previous).set(nodeId, {
          nodes: [...nodes.values()], relationships: [...relationships.values()], nextCursor: page.nextCursor,
        });
      });
    } catch (error) {
      setErrors((previous) => new Map(previous).set(nodeId, extractApiError(error, "Could not load neighbors.")));
    } finally {
      setLoading((previous) => {
        const next = new Set(previous);
        next.delete(nodeId);
        return next;
      });
    }
  }

  const { graphData, nodesById, edgesById } = useMemo(() => {
    const nodesById = new Map(graph.nodes.map((node) => [node.elementId, node]));
    const edgesById = new Map(graph.relationships.map((edge) => [edge.elementId, edge]));
    for (const page of expansions.values()) {
      for (const node of page.nodes) nodesById.set(node.elementId, node);
      for (const edge of page.relationships) edgesById.set(edge.elementId, edge);
    }
    const nodes: GraphNodeDatum[] = [...nodesById.values()].map((node) => ({
      id: node.elementId,
      label: displayLabel(node),
      color: colorForLabels(node.labels),
      node,
    }));
    const links: GraphLinkDatum[] = [...edgesById.values()].map((rel) => ({
      source: rel.startNodeElementId,
      target: rel.endNodeElementId,
      label: rel.relType,
      relationship: rel,
    }));
    return { graphData: { nodes, links }, nodesById, edgesById };
  }, [graph, expansions]);

  const node = selected?.kind === "node" ? nodesById.get(selected.id) : undefined;
  const relationship = selected?.kind === "relationship" ? edgesById.get(selected.id) : undefined;
  const inspection: Neo4jNodeInspectorSelection | null = node ? { kind: "node", node }
    : relationship ? { kind: "relationship", relationship } : null;
  if (selected && !inspection) setSelected(null);

  const nodeId = node?.elementId;
  const branch = nodeId ? expansions.get(nodeId) : undefined;
  const pending = nodeId ? loading.has(nodeId) : false;
  const error = nodeId ? errors.get(nodeId) : null;

  if (graph.nodes.length === 0) {
    return <div className="neo4j-graph-empty">No graph data</div>;
  }

  return (
    <div className="neo4j-graph-view">
      <ForceGraph2D
        graphData={graphData}
        nodeId="id"
        nodeLabel="label"
        nodeColor="color"
        linkLabel="label"
        linkDirectionalArrowLength={4}
        linkDirectionalArrowRelPos={1}
        onNodeClick={(n) => setSelected({ kind: "node", id: (n as GraphNodeDatum).id })}
        onLinkClick={(l) => setSelected({ kind: "relationship", id: (l as GraphLinkDatum).relationship.elementId })}
      />
      {inspection && <Neo4jNodeInspector selection={inspection} onClose={() => setSelected(null)}
        actions={nodeId && expand && <div className="neo4j-neighbor-actions">
          {!branch && <button disabled={pending} onClick={() => void load(nodeId, null)}>Expand neighbors</button>}
          {branch?.nextCursor && <button disabled={pending} onClick={() => void load(nodeId, branch.nextCursor)}>
            Load more neighbors
          </button>}
          {branch && <button disabled={pending} onClick={() => setExpansions((previous) => {
            const next = new Map(previous);
            next.delete(nodeId);
            return next;
          })}>Collapse neighbors</button>}
          {branch?.nodes.length === 0 && <span>No neighbors found</span>}
          {pending && <span role="status">Loading neighbors…</span>}
          {error && <span role="alert">{error}</span>}
        </div>} />}
    </div>
  );
}
