import type { PlanNode } from "../../api/session";

function PlanBranch({ node }: { node: PlanNode }) {
  return (
    <li>
      <strong>{node.operation}</strong>
      {node.relation && <span> on {node.relation}</span>}
      <span> · Cost {node.startupCost}–{node.totalCost} · {node.estimatedRows} estimated rows</span>
      {node.children.length > 0 && (
        <ul>{node.children.map((child, index) => <PlanBranch key={index} node={child} />)}</ul>
      )}
    </li>
  );
}

export function PgExplainView({ plan }: { plan: PlanNode }) {
  return (
    <section className="table-preview" aria-label="Estimated PostgreSQL plan">
      <h3>Estimated plan</h3>
      <ul><PlanBranch node={plan} /></ul>
    </section>
  );
}
