//! Provider-only response atoms are never public Items or an admission grant.
use super::*;
use ash_core::{BudgetCheckpoint, Continuation, ProviderData};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProviderAtom {
    pub after: usize,
    pub data: ProviderData,
}

pub(crate) struct ProviderResponse {
    pub usage_delta: ash_core::Usage,
    pub id: ItemId,
    pub atoms: Vec<ProviderAtom>,
    pub reset: bool,
    pub ends_response: bool,
    pub budget: Option<BudgetCheckpoint>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Boundary {
    pub(super) execution: Uuid,
    consumed: Position,
    public_atoms: usize,
    reset: bool,
    ends_response: bool,
}

impl ProviderAtom {
    pub(crate) fn check_batch(atoms: &[Self], public_atoms: usize) -> Result<()> {
        let mut previous = 0;
        for atom in atoms {
            if atom.after < previous
                || atom.after > public_atoms
                || [&atom.data.route, &atom.data.protocol, &atom.data.model]
                    .iter()
                    .any(|name| name.is_empty())
            {
                return Err(AppError::Forbidden.into());
            }
            previous = atom.after;
        }
        Ok(())
    }
}

pub(super) fn write(
    tx: &Transaction<'_>,
    scope: BranchScope,
    branch: &Branch,
    execution: ExecutionId,
    response: &ProviderResponse,
    public_atoms: usize,
) -> Result<Cut> {
    if !response.ends_response
        && (!response.reset || !response.atoms.is_empty() || public_atoms != 0)
    {
        return Err(AppError::Conflict.into());
    }
    ProviderAtom::check_batch(&response.atoms, public_atoms)?;
    let encoded = super::super::encode(&response.atoms)?;
    let budget = response
        .budget
        .as_ref()
        .map(super::super::encode)
        .transpose()?;
    check_budget(budget.as_deref(), response.ends_response)?;
    let (route, consumed) = tx
        .query_row(
            "SELECT json_extract(config,'$.model'), consumed_through FROM sessions
         WHERE id=?1 AND execution_id=?2 AND execution_branch_id=?3 AND selected_branch_id=?3",
            params![
                scope.session_id.to_string(),
                execution.0.to_string(),
                scope.branch_id.to_string()
            ],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    position(row, "consumed_through")?,
                ))
            },
        )
        .map_err(db)?;
    let consumed = consumed.ok_or(AppError::Conflict)?;
    if response
        .atoms
        .iter()
        .any(|atom| Some(atom.data.route.as_str()) != route.as_deref())
    {
        return Err(AppError::Forbidden.into());
    }
    let at = reserve_output(tx, scope, branch, response.id)?;
    let span = append_span(tx, scope, branch.head, at)?;
    tx.execute(
        "INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,provider,response_budget)
        VALUES (?1,?2,?3,?4,'provider_response','private',?5,?6,?7)",
        params![
            response.id.to_string(),
            scope.session_id.to_string(),
            scope.branch_id.to_string(),
            integer(at.get())?,
            super::super::encode(&Boundary {
                execution: execution.0,
                consumed,
                public_atoms,
                reset: response.reset,
                ends_response: response.ends_response
            })?,
            encoded,
            budget,
        ],
    )
    .map_err(db)?;
    tx.execute(
        "UPDATE branches SET head_span_id=?3,head_position=?4 WHERE session_id=?1 AND id=?2",
        params![
            scope.session_id.to_string(),
            scope.branch_id.to_string(),
            span.to_string(),
            integer(at.get())?
        ],
    )
    .map_err(db)?;
    Ok(Cut { span, position: at })
}

pub(super) struct Replay {
    pub public_atoms: usize,
    pub reset: bool,
    pub ends_response: bool,
    pub atoms: Vec<(usize, Continuation)>,
    pub bytes: usize,
    pub budget: Option<BudgetCheckpoint>,
}

fn check_budget(raw: Option<&str>, ends_response: bool) -> Result<()> {
    if raw.is_some() && !ends_response {
        return Err(AppError::Forbidden.into());
    }
    Ok(())
}

pub(super) fn read(
    row: &Row<'_>,
    execution: Uuid,
    consumed: Position,
    route: Option<&str>,
    erased: bool,
    ignore_atoms: bool,
) -> Result<Replay> {
    let field = |column: usize| {
        row.get_ref(column)
            .and_then(|v| Ok(v.as_str()?))
            .map_err(db)
    };
    let body = field(3)?;
    let encoded = if erased {
        if row.get_ref(4).map_err(db)?.data_type() != rusqlite::types::Type::Null {
            return Err(AppError::Forbidden.into());
        }
        "[]"
    } else {
        field(4)?
    };
    let boundary: Boundary = serde_json::from_str(body).map_err(|_| AppError::Forbidden)?;
    let atoms: Vec<ProviderAtom> =
        serde_json::from_str(encoded).map_err(|_| AppError::Forbidden)?;
    ProviderAtom::check_batch(&atoms, boundary.public_atoms)?;
    if boundary.execution != execution
        || boundary.consumed != consumed
        || (!boundary.ends_response
            && (!boundary.reset || !atoms.is_empty() || boundary.public_atoms != 0))
    {
        return Err(AppError::Forbidden.into());
    }
    let raw_budget = row
        .get_ref("response_budget")
        .and_then(|value| Ok(value.as_str_or_null()?))
        .map_err(db)?;
    check_budget(raw_budget, boundary.ends_response && !erased)?;
    let budget = if ignore_atoms {
        None
    } else {
        raw_budget
            .map(serde_json::from_str::<BudgetCheckpoint>)
            .transpose()
            .map_err(|_| AppError::Forbidden)?
    };
    Ok(Replay {
        public_atoms: boundary.public_atoms,
        reset: boundary.reset,
        ends_response: boundary.ends_response,
        atoms: atoms
            .into_iter()
            .filter(|atom| !ignore_atoms && Some(atom.data.route.as_str()) == route)
            .map(|atom| {
                let ProviderData {
                    tools_hash,
                    protocol,
                    model,
                    data,
                    ..
                } = atom.data;
                (
                    atom.after,
                    Continuation {
                        tools_hash,
                        protocol,
                        model,
                        data,
                    },
                )
            })
            .collect(),
        bytes: encoded.len() + raw_budget.map_or(0, str::len),
        budget,
    })
}

#[cfg(test)]
#[path = "provider_tests.rs"]
mod tests;
